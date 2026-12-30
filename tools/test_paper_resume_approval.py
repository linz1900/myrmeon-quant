"""Synthetic operator review. No Service, real operator or live approval store."""
from contextlib import nullcontext, redirect_stdout
import importlib.util
from io import StringIO
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "paper_operator", Path(__file__).resolve().parents[1] / "release/runtime/Myrmeon.py")
cli = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cli)


class PaperResumeApproval(unittest.TestCase):
    def setUp(self):
        # Match the import root of a normal Myrmeon.py invocation.
        self.enterContext(patch.object(sys, "path", [str(Path(spec.origin).parent), *sys.path]))
        self.lane = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.store = self.lane / "approvals.json"
        self.now = 1_800_000_000_000_000_000
        self.expiry = self.now + 7_200_000_000_123
        management = dict(principal="test-owner", approvals_file=str(self.store), managed_strategies=["sample"])
        domain = dict(account="synthetic", risk_domain="isolated")
        cli.write(self.lane / "service.json", dict(mode="PAPER", strategy_management=management, domain=domain))
        cli.write(self.lane / "control.json", dict(mode="PAPER", principal="test-owner", scope="one"))
        cli.write(self.lane / "venue.json", {})
        grant = dict(schema="myrmeon-strategy-execution-authorization/1", authorization_ref="initial-deadline",
                     strategy_id="sample", strategy_version="v1", manifest_digest="a"*64,
                     max_order_deadline_ns=500, auth_generation=1)
        self.original = dict(approval_ref="initial", action="submit_strategy_plan", scope="deploy",
                             principal="test-owner", risk_domain="isolated", lane_scope="one", mode="PAPER",
                             digest="b"*64, approved_by="synthetic-operator", expires_at_ns=self.expiry,
                             deadline_authorization=grant)
        cli.write(self.store, dict(schema="myrmeon-mcp-approvals/1", approvals=[self.original]))
        self.initial_bytes = self.store.read_bytes()
        self.entry = dict(strategy_id="sample", strategy_version="v1", install_id="first",
                          manifest_digest="a"*64, validation_digest="b"*64, program_digest="c"*64,
                          stage="PAUSED", stopped=True, authorization_expired=False,
                          approval_hash=cli.sha256(b"initial").hexdigest(), management_principal="test-owner",
                          approval_content_digest=cli._desk_digest(self.original), expires_at_ns=self.expiry,
                          deadline_authorization=grant, pause=dict(schema="myrmeon-paper-pause/1", seal="d"*64),
                          order_timeline=dict(stream_id="test-stream", scope="one", account="synthetic"),
                          execution_scope=dict(venue="sim", instrument="BTCUSDT", product="SPOT"))
        self.run_binding = {k: self.entry[k] for k in
                            ("strategy_version", "install_id", "manifest_digest", "order_timeline", "execution_scope")}
        self.request = dict(schema="myrmeon-paper-resume/1", control_protocol="myrmeon-strategy-control/1",
                            lifecycle_command_id="try-1", expected_auth_generation=7, target_auth_generation=8,
                            writer_instance_id="first-writer", service_epoch=3, account_witness_digest="e"*64,
                            stream_id="test-stream", pause_seal="d"*64, strategy_id="sample", install_id="first",
                            manifest_digest="a"*64, validation_digest="b"*64, program_digest="c"*64)
        self.enterContext(patch.object(cli.time, "time_ns", return_value=self.now))
        self.enterContext(patch.object(cli, "native", side_effect=self.native))
        self.enterContext(patch.object(cli, "_paper_operator", return_value="synthetic-operator"))
        self.enterContext(patch.object(cli, "_paper_approval_lock", side_effect=lambda _: nullcontext()))
        self.confirm = self.enterContext(patch.object(cli, "_paper_confirm", return_value=True))
        self.argv = ["Myrmeon.py", "approve-paper", "--resume-paused-strategy", "--strategy", "sample",
                     "--command-id", "try-1", "--lane", str(self.lane)]

    def native(self, program, *args):
        self.assertEqual(program, "myrmeon-control")
        self.assertNotIn("--approval", args)
        action = args[args.index("--action") + 1]
        if action == "strategy-status":
            return dict(status="OK", protocol="myrmeon-strategy-control/1", strategies=[self.entry])
        self.assertEqual(action, "strategy-review")
        preview = cli.document(Path(args[args.index("--request") + 1]))
        self.assertEqual(preview["operation"], "resume-paused-strategy")
        self.assertEqual(preview["run"], self.run_binding)
        self.assertEqual(preview.get("gateway_approval_ref"), self.request.get("gateway_approval_ref"))
        return dict(status="REVIEWED", command_id="try-1", approved=False, reason="RESUME_APPROVAL_REQUIRED",
                    request=dict(self.request), digest=cli._desk_digest(self.request),
                    original_approval_digest=cli._desk_digest(self.original), original_expires_at_ns=self.expiry,
                    original_grant_digest=cli._desk_digest(self.original["deadline_authorization"]),
                    gateway_required="gateway_approval_ref" in self.request)

    def shared(self):
        self.entry["pause"]["schema"] = "myrmeon-paper-pause/4"
        self.request.update(schema="myrmeon-paper-resume/4", gateway_approval_ref="gateway-7", settlement_digest="f"*64)
        self.argv.extend(["--gateway-approval-ref", "gateway-7"])

    def invoke(self, *extra, expected=0):
        output = StringIO()
        with patch.object(sys, "argv", [*self.argv, *extra]), redirect_stdout(output), patch.object(sys, "stderr", StringIO()):
            self.assertEqual(cli.main(), expected)
        return None if expected else json.loads(output.getvalue())

    def test_native_canonical_bytes_keep_utf8_and_exact_positive_nanoseconds(self):
        payload = dict(name="\u03b1-\u684c", expires_at_ns=self.expiry, generation=8)
        canonical = '{"expires_at_ns":1800007200000000123,"generation":8,"name":"\u03b1-\u684c"}'
        self.assertEqual(cli._desk_digest(payload), cli.sha256(canonical.encode("utf-8")).hexdigest())

    def test_resume_without_delegation_or_submission(self):
        reviewed = self.invoke("--digest", cli._desk_digest(self.request))
        first, worker = cli.document(self.store)["approvals"]
        self.assertEqual(first, self.original)
        self.assertEqual(worker["action"], "resume_paused_strategy")
        self.assertEqual(worker["expires_at_ns"], self.expiry)
        self.assertEqual(worker["deadline_authorization"],
                         dict(first["deadline_authorization"], auth_generation=8,
                              authorization_ref=reviewed["approval_ref"]))
        self.confirm.assert_called_once()

    def test_shared_requires_two_consents_and_one_exact_request(self):
        self.shared()
        self.confirm.side_effect = [True, False]
        self.assertEqual(self.invoke("--digest", cli._desk_digest(self.request))["status"], "CANCELLED")
        self.assertEqual(self.store.read_bytes(), self.initial_bytes)
        self.confirm.side_effect = [True, True]
        reply = self.invoke("--digest", cli._desk_digest(self.request))
        _, worker, gateway = cli.document(self.store)["approvals"]
        self.assertEqual(gateway, dict(worker, scope="gateway", action="resume_shared_paper_strategy",
                                       approval_ref=reply["gateway_approval_ref"]))
        self.assertNotEqual(worker["approval_ref"], gateway["approval_ref"])
        self.assertEqual(gateway["digest"], cli._desk_digest(self.request))
        self.assertEqual(gateway["expires_at_ns"], self.expiry)
        self.assertEqual(self.confirm.call_count, 4)
        for call in self.confirm.call_args_list:
            self.assertIn(str(self.expiry), call.args[0])
            self.assertIn(".000000123 UTC", call.args[0])

    def test_install_switch_during_gateway_review_cannot_save_either_approval(self):
        self.shared()
        digest = cli._desk_digest(self.request)
        with patch.object(cli, "_selected_approval", side_effect=ValueError("Installation changed")) as selected:
            self.confirm.side_effect = [True, False, True, True]
            self.assertEqual(self.invoke("--digest", digest)["status"], "CANCELLED")
            selected.assert_not_called()
            self.invoke("--digest", digest, expected=2)
            selected.assert_called_once_with()
        self.assertEqual(self.store.read_bytes(), self.initial_bytes)

    def test_writer_change_after_confirmation_keeps_deployment_only(self):
        path = self.lane / "review.json"
        cli.write(path, dict(operation="resume-paused-strategy", run=self.run_binding))
        def restart(_):
            self.request["writer_instance_id"] = "replacement"
            return True
        self.confirm.side_effect = restart
        self.invoke("--input", str(path), expected=2)
        self.confirm.assert_called_once()
        self.assertEqual(self.store.read_bytes(), self.initial_bytes)

    def test_expiry_while_reviewing_never_creates_a_receipt(self):
        def wait(_):
            cli.time.time_ns.return_value = self.expiry
            return True
        self.confirm.side_effect = wait
        self.invoke("--digest", cli._desk_digest(self.request), expected=2)
        self.confirm.assert_called_once()
        self.assertEqual(self.store.read_bytes(), self.initial_bytes)

    def test_rejects_delegation_changed_digest_and_missing_original_before_consent(self):
        current = cli._desk_digest(self.request)
        self.invoke("--digest", current, "--delegated-only", "--principal", "test-owner", expected=2)
        self.invoke("--digest", "0"*64, expected=2)
        self.store.write_text(json.dumps(dict(schema="myrmeon-mcp-approvals/1", approvals=[])), encoding="utf-8")
        self.invoke("--digest", current, expected=2)
        self.confirm.assert_not_called()
        self.assertEqual(cli.document(self.store)["approvals"], [])


if __name__ == "__main__":
    unittest.main()
