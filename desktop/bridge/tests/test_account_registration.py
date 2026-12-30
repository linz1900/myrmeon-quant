"""Desktop recovery requires a registered writer. Never launch from a receipt."""
from pathlib import Path
from types import SimpleNamespace
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / "desktop/bridge"), str(ROOT / "release/runtime")]
import Myrmeon as cli
from operator_live import Operator, PersonalOperator


class AccountRegistration(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.op = PersonalOperator(root, root/"program")
        self.op.check()
        self.enterContext(patch.object(self.op, "cli", return_value=cli))
        self.rows = []
        self.native = self.enterContext(patch.object(cli, "native", return_value={"accounts":self.rows}))
        self.resume = self.enterContext(patch.object(cli, "resume_personal_account"))

    def test_account_ready_is_independent_of_market_connection(self):
        status = dict(economic_restore_complete=True, send_control="AUTHORIZED",
                      responsibilities=dict(risk=dict(account_runtime=dict(sync_ready=True))))
        for readers in [[], [dict(session=1)]]:
            self.native.return_value = dict(status, market=dict(readers=readers))
            row = {}
            self.op._service_summary(cli, self.op.root, False, row)
            self.assertEqual(row["service_status"], "available")
            self.assertEqual(row["market_data_disconnected"], not readers)
        self.assertEqual(self.native.call_count, 2)

    def test_liability_replay_is_separate_from_current_wallet_readiness(self):
        for ready in (False, True):
            self.native.return_value = dict(
                economic_restore_complete=True, send_control="AUTHORIZED",
                recovery_basis="PERSONAL_LIABILITY_ONLY", current_resources_required=True,
                recovery_proof=dict(local_order_coverage=True, account_history=False),
                responsibilities=dict(risk=dict(account_runtime=dict(sync_ready=ready),
                                                account_watch=dict(trusted=ready))))
            row = {}
            self.op._service_summary(cli, self.op.root, True, row)
            self.assertEqual(row["service_status"], "available" if ready else "sync_unverified")
            self.assertEqual(row["service_control"]["recovery_basis"], "PERSONAL_LIABILITY_ONLY")
            self.assertIs(row["service_control"]["current_resources_required"], True)
            self.assertFalse(row["service_control"]["recovery_proof"]["account_history"])
            self.assertIs(row["service_control"]["account_sync_ready"], ready)

    def test_resume_keeps_narrow_scope_in_the_verified_reply(self):
        self.resume.return_value = dict(
            restore_reason="PERSONAL_LIABILITY_RECOVERED_CURRENT_RESOURCES_REQUIRED",
            recovery_proof=dict(local_order_coverage=True, account_history=False,
                                reverse_inventory="false", private_field="not exported"))
        with patch.object(self.op, "_current_lane", return_value=self.op.root):
            reply = self.op.resume_account("demo")
        self.assertEqual(reply, dict(schema="myrmeon-personal-resume/1", account_id="demo", status="OK",
                                     recovery_basis="PERSONAL_LIABILITY_ONLY", current_resources_required=True,
                                     recovery_proof=dict(local_order_coverage=True, account_history=False)))
        self.resume.assert_called_once()

    def test_sync_alone_does_not_complete_a_blocked_recovery(self):
        self.native.return_value = dict(
            economic_restore_complete=False, restore_epoch=2, market=dict(readers=[]),
            recovery_proof=dict(local_order_coverage=False, account_history=True, reverse_inventory=False),
            responsibilities=dict(risk=dict(account_runtime=dict(sync_ready=True), account_watch=dict(trusted=True))))
        row = {}
        self.op._service_summary(cli, self.op.root, True, row)
        self.assertEqual(row["service_status"], "needs_review")
        self.assertIs(row["service_control"]["account_sync_ready"], True)
        self.assertIs(row["market_data_disconnected"], True)
        self.assertIs(row["service_control"]["recovery_proof"]["local_order_coverage"], False)
        self.resume.assert_not_called()

    def test_no_receipt_fallback_even_when_files_exist(self):
        identity = "c"*32
        path = self.op.root/"manual-contracts"/(identity+".review.json")
        path.parent.mkdir(exist_ok=True)
        path.write_text("invalid", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "Account not found"):
            self.op.manage(dict(id=identity, operation="RESUME_ACCOUNT"))
        self.resume.assert_not_called()
        self.native.assert_called_once()
        self.assertEqual(path.read_text(), "invalid")

    def test_matching_legacy_digest_cannot_reopen_old_service(self):
        sealed = Operator(self.op.root, self.op.program)
        self.enterContext(patch.object(sealed, "check"))
        self.enterContext(patch.object(sealed, "cli", return_value=cli))
        for venue, product in (("binance","SPOT"), ("binance","PERP"), ("polymarket","PREDICTION_CLAIM")):
            for operator in ("personal-order-v1","operator-old","private-operator"):
                with self.subTest(product=product, operator=operator):
                    svc = dict(mode="LIVE", account_schema="myrmeon-account/2",domain=dict(venue=venue, product=product, account="demo",risk_domain="acct"),
                        venue=dict(credential_revision=1), execution_risk=dict(manual_operator=operator),
                        account_policy=dict(schema="personal-policy/1"), execution_authorizations=[])
                    digest = cli._desk_digest(svc)
                    path = self.op.root/"live"/"owner-demo"/digest[:24]/"service.json"
                    path.parent.mkdir(parents=True)
                    cli.write(path,svc)
                    self.rows[:] = [dict(account_id="demo",revision=1, live_enabled=True, state="CONFIGURED",
                        environment="LIVE",venue=venue,product=product,service_config=str(path),
                        registered_revision=1,registered_risk_domain="acct",registered_lane_sha256=digest,
                        approved_lane_sha256=digest)]
                    operation = dict(id="demo",operation="RESUME_ACCOUNT")
                    for profile in (self.op, sealed):
                        self.resume.reset_mock()
                        if operator == "private-operator":
                            self.assertEqual(profile.manage(operation)["status"], "OK")
                            self.resume.assert_called_once()
                            self.assertEqual(self.resume.call_args.args[0], path.parent)
                        else:
                            with self.assertRaises(ValueError):
                                profile.manage(operation)
                            self.resume.assert_not_called()
                    self.assertEqual(cli.document(path), svc)

    def test_retired_single_receipt_never_reaches_dispatch(self):
        identity, digest = "a"*32, "b"*64
        folder = self.op.root / "manual-contracts"
        folder.mkdir()
        cli.write(folder / (identity + ".json"), {"kind": "SINGLE_EXECUTION"})
        cli.write(folder / (identity + ".review.json"), {"review": digest, "strategy": "single-order"})
        sealed = Operator(self.op.root, self.op.program)
        with patch.object(sealed, "check"), patch.object(sealed, "cli", return_value=cli), \
                patch.object(cli, "connect_live") as connect:
            for operator in (self.op, sealed):
                with self.assertRaisesRegex(ValueError, "REINITIALIZE_REQUIRED"):
                    operator.confirm(identity, digest)
            connect.assert_not_called()
        self.assertFalse((folder / (identity + ".submitted.json")).exists())

    def test_sealed_profile_manual_actions_require_current_registration(self):
        sealed = Operator(self.op.root, self.op.program)
        with patch.object(sealed, "check") as check, patch.object(sealed, "cli", return_value=cli), \
                patch.object(cli, "personal_control") as control:
            for req in [dict(operation="RESUME_ACCOUNT", id="demo"),
                        dict(operation="WITHDRAW", account="demo", request_id="one")]:
                with self.assertRaisesRegex(ValueError, "Account not found"):
                    sealed.manage(req)
            self.assertEqual(check.call_count, 2)
            control.assert_not_called()
            self.resume.assert_not_called()

    def test_incompatible_profile_explicitly_requires_reinitialization(self):
        self.rows.append(dict(account_id="demo", environment="LIVE", state="CONFIGURED", live_enabled=True))
        with patch.object(cli, "registered_lane", side_effect=ValueError(cli.REINITIALIZE_REQUIRED)):
            row, = self.op.accounts()["accounts"]
        self.assertEqual(row["detail"], "REINITIALIZE_REQUIRED")
        self.assertFalse(row["allowed_actions"])
        self.assertNotIn("recovery_receipt", row)
        self.resume.assert_not_called()

    def test_missing_or_stale_account_schema_does_not_write_or_restore(self):
        for schema in (None, "myrmeon-account/1"):
            with self.subTest(schema=schema):
                svc = dict(mode="LIVE", domain=dict(account="demo", venue="binance", product="SPOT", risk_domain="acct"),
                           venue=dict(credential_revision=1), execution_risk=dict(manual_operator="private-operator"),
                           account_policy=dict(schema="personal-policy/1"), execution_authorizations=[])
                if schema:
                    svc["account_schema"] = schema
                lane = self.register(svc)
                original = (lane / "service.json").read_bytes()
                row, = self.op.accounts()["accounts"]
                self.assertEqual(row["detail"], "REINITIALIZE_REQUIRED")
                self.assertFalse(row["allowed_actions"])
                with self.assertRaisesRegex(ValueError, "REINITIALIZE_REQUIRED"):
                    self.op.manage(dict(id="demo", operation="RESUME_ACCOUNT"))
                self.assertEqual(list(lane.iterdir()), [lane / "service.json"])
                self.assertEqual((lane / "service.json").read_bytes(), original)
                self.resume.assert_not_called()

    def test_local_database_diagnosis_is_read_only_and_bound_to_registration(self):
        for host in ("127.0.0.1", "remote.example"):
            pg = dict(host=host, port=5432, user="demo", database="journal")
            svc = dict(mode="LIVE", domain=dict(account="demo", venue="binance", product="SPOT", risk_domain="acct"),
                       venue=dict(credential_revision=1), recovery=dict(pg=pg))
            lane = self.register(svc)
            cli.write(lane / "journal.json", dict(pg=pg))
            with patch.object(cli.socket, "create_connection", side_effect=ConnectionRefusedError()) as connect:
                row, = self.op.accounts()["accounts"]
                self.assertEqual(row["detail"], "REINITIALIZE_REQUIRED")
                self.assertFalse(row["allowed_actions"])
                if host == "127.0.0.1":
                    self.assertEqual(row["database_issue"], "RECOVERY_DB_UNREACHABLE")
                    self.assertLessEqual(connect.call_args.kwargs["timeout"], .2)
                    connect.assert_called_once()
                    connect.reset_mock()
                else:
                    self.assertIsNone(row["database_issue"])
                self.rows[0]["registered_lane_sha256"] = "0"*64
                self.assertIsNone(cli.local_database_issue(self.op.root, self.rows[0]))
                connect.assert_not_called()
        self.resume.assert_not_called()

    def test_matching_static_registration_cannot_grant_manual_authority(self):
        for venue, product in (("binance", "SPOT"), ("binance", "PERP"), ("polymarket", "PREDICTION_CLAIM")):
            for operator in ("operator-static", "private-operator"):
                with self.subTest(product=product, operator=operator):
                    svc = dict(mode="LIVE", account_schema="myrmeon-account/2", domain=dict(venue=venue, product=product, account="demo", risk_domain="acct"),
                        venue=dict(credential_revision=1), execution_risk=dict(manual_operator=operator),
                        account_policy=dict(schema="personal-policy/1"),
                        execution_authorizations=[dict(authorization_ref="operator-static", strategy_id="A")])
                    digest = cli._desk_digest(svc)
                    lane = self.op.root / "live" / "owner-demo" / digest[:24]
                    lane.mkdir(parents=True)
                    cli.write(lane / "service.json", svc)
                    account = dict(account_id="demo", revision=1, live_enabled=True, state="CONFIGURED",
                        environment="LIVE", venue=venue, product=product, service_config=str(lane / "service.json"),
                        registered_revision=1, registered_risk_domain="acct", registered_lane_sha256=digest,
                        approved_lane_sha256=digest)
                    self.rows[:] = [account]
                    self.assertEqual(cli.registered_lane(self.op.root, account), lane)
                    row, = self.op.accounts()["accounts"]
                    self.assertFalse(row["allowed_actions"])
                    self.assertNotIn("ticket_defaults", row)
                    with self.assertRaises(ValueError):
                        self.op.manage(dict(operation="RESUME_ACCOUNT", id="demo"))
                    with patch.object(cli, "single_execution") as submit, self.assertRaises(ValueError):
                        cli.desktop_contract(SimpleNamespace(start=True), self.op.root, lane,
                                             {"kind":"SINGLE_EXECUTION"}, account, 1)
                    submit.assert_not_called()
                    self.resume.assert_not_called()

    def test_refused_control_requires_verified_exit_before_offering_cold_restore(self):
        import json
        import os
        import subprocess
        svc = dict(mode="LIVE", account_schema="myrmeon-account/2", domain=dict(account="demo", venue="binance", product="SPOT", risk_domain="acct"),
                   venue=dict(credential_revision=1), execution_risk=dict(manual_operator="private-operator"),
                   account_policy=dict(schema="personal-policy/1"), execution_authorizations=[])
        lane = self.register(svc)
        cli.write(lane/"launch.json", {"review":"first"})
        pid = subprocess.Popen([sys.executable, "-B", "-c", "pass"])
        pid.wait(timeout=10)
        def check(error, previous, allowed):
            self.native.side_effect = [{"accounts":self.rows}, error]
            report = dict(launch_id="first", pid=pid.pid, components={"service":{"pid":previous}, "journal":{"pid":pid.pid}})
            (lane / "supervisor-report.json").write_text(json.dumps(report), encoding="utf-8")
            row, = self.op.accounts()["accounts"]
            self.assertEqual(row["allowed_actions"], allowed)
            self.assertEqual(row["service_status"], "offline" if "resume" in allowed else "control_unavailable")
            self.resume.assert_not_called()
        refused = ValueError("invalid input: control connect: Connection refused (os error 111)")
        check(refused, os.getpid(), ["retry"])
        check(refused, None, ["retry"])
        check(ValueError("unverified"), pid.pid, ["retry"])
        check(subprocess.TimeoutExpired("status", 3), pid.pid, ["retry"])
        check(refused, pid.pid, ["resume"])
        check(ValueError("control connect: 连接被拒绝 (os error 10061)"), pid.pid, ["resume"])

    def test_failed_service_exit_requires_matching_terminal_record_and_dead_processes(self):
        import json
        import os
        import subprocess
        import time
        lane = self.op.root
        children = [subprocess.Popen([sys.executable, "-B", "-c", "pass"]) for _ in range(3)]
        for child in children:
            child.wait(timeout=10)
        supervisor, journal, service = (child.pid for child in children)
        cli.write(lane/"launch.json", {"review":"original"})
        cli.write(lane/"journal-ready.json", {"pid":journal})
        failure = dict(schema="myrmeon-fault-observation/1", mode="LIVE", scope="demo", pid=service,
                       source="TRADING_SERVICE", kind="PROCESS_FAILURE", phase="FAILED",
                       observed_at_ns=max(time.time_ns(), (lane/"journal-ready.json").stat().st_mtime_ns))
        report = dict(schema="myrmeon-lane-status/1", mode="LIVE", scope="demo", pid=supervisor,
                      launch_id="first", state="FAILED", components={
                          "journal":{"status":"READY", "pid":journal},
                          "service":{"status":"FAILED", "detail":f"invalid input: service exited (exit code: 1); see {lane / 'service.log'}"}})
        log = lane/"service.log"
        log.write_text("trading service failed: invalid input: Polymarket: CLOB_AUTH_REJECTED\n", encoding="utf8")
        path = lane/"supervisor-report.json"
        cli.write(path, report)
        stamp = failure["observed_at_ns"] + 100_000_000
        os.utime(path, ns=(stamp, stamp))
        def read(**changes):
            (lane/"service-status.faults.jsonl").write_text(json.dumps(dict(failure,**changes))+"\n", encoding="utf8")
            self.native.side_effect = ValueError("control connect: refused (os error 10061)")
            row = {}
            self.op._service_summary(cli, lane, False, row)
            self.resume.assert_not_called()
            return row
        before = path.read_bytes()
        self.assertEqual(read()["detail"], "CLOB_AUTH_REJECTED")
        self.assertEqual(read()["allowed_actions"], ["resume"])
        self.assertEqual(path.read_bytes(), before)
        for change in [dict(scope="other"), dict(mode="PAPER"), dict(pid=os.getpid()), dict(pid=journal),
                       dict(source="READER"), dict(phase="STARTING"), dict(observed_at_ns=1),
                       dict(observed_at_ns=stamp+1_000_000), dict(pid=None)]:
            self.assertEqual(read(**change)["allowed_actions"], ["retry"], change)
        log.write_text("unexpected sensitive text", encoding="utf8")
        self.assertIsNone(read()["detail"])
        report["components"]["service"]["detail"] = "service readiness timed out"
        path.write_text(json.dumps(report), encoding="utf8")
        self.assertEqual(read()["allowed_actions"], ["retry"])
        report["components"]["service"]["pid"] = service
        path.write_text(json.dumps(report), encoding="utf8")
        self.assertEqual(read()["allowed_actions"], ["resume"])

    def register(self, svc):
        digest = cli._desk_digest(svc)
        lane = self.op.root / "live" / "owner-demo" / digest[:24]
        lane.mkdir(parents=True)
        cli.write(lane / "service.json", svc)
        self.rows[:] = [dict(account_id="demo", revision=1, live_enabled=True, state="CONFIGURED",
                             environment="LIVE", venue="binance", product=svc["domain"]["product"],
                             service_config=str(lane / "service.json"), registered_revision=1,
                             registered_risk_domain="acct", registered_lane_sha256=digest, approved_lane_sha256=digest)]
        return lane

    def test_perp_strategy_restore_requires_registered_static_service_and_original_review(self):
        svc = dict(mode="LIVE", account_schema="myrmeon-account/2", domain=dict(account="demo", venue="binance", product="PERP", risk_domain="acct",
                   instrument="BTCUSDT", margin_policy="FIXED_USDM_BOOKS_V1"), venue=dict(credential_revision=1),
                   execution_risk=dict(manual_operator="operator-original"), recovery={"pg":{"database":"synthetic"}},
                   execution_authorizations=[dict(authorization_ref="operator-original", strategy_id="A")])
        lane = self.register(svc)
        for name in ("reader","worker","journal","supervisor","control"):
            cli.write(lane/(name+".json"), {})
        folder = self.op.root/"manual-contracts"
        folder.mkdir()
        receipt = "a"*32
        intent = dict(kind="CONTINUOUS", expires_at="2025-01-01T00:00:00Z")
        digest = cli.connection_id(lane, intent, True)
        cli.write(folder/(receipt+".json"), intent)
        cli.write(folder/(receipt+".review.json"), dict(review=digest, lane=lane.relative_to(self.op.root).as_posix(), strategy="A"))
        cli.write(folder/(receipt+".submitted.json"), dict(review_sha256=digest))
        req = dict(id=receipt, operation="RESUME_OWNER")
        with patch.object(cli,"resume_owner") as resume:
            with patch.dict(self.rows[0], registered_revision=2), self.assertRaises(ValueError):
                self.op.manage(req)
            resume.assert_not_called()
            self.native.side_effect = [{"accounts":self.rows}, dict(status="OK",contract="operator-original",strategy="A")]
            self.assertEqual(self.op.manage(req)["status"], "OK")
            self.assertEqual(resume.call_args.args, (lane,))
            self.resume.assert_not_called()
            self.assertIn("operator-contract", self.native.call_args.args)
            self.assertNotIn("SUBMIT", self.native.call_args.args)
            (lane / "worker.json").write_text('{"changed":true}', encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "configuration changed"):
                self.op.manage(req)
            resume.assert_called_once()
