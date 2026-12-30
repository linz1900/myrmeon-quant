"""PAPER lifecycle review and dispatch using synthetic files and a local control double."""
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import workbench_bridge as bridge


class PaperTransition(unittest.TestCase):
    def setUp(self):
        self.lane = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.control = self.lane / "control.json"
        self.service = self.lane / "service.json"
        self.service.write_text(json.dumps(dict(mode="PAPER", recovery=dict(ordinary_paper_restart=True),
                                                status_file=str(self.lane / "state.json"))))
        self.registry = self.lane / "state.paper-registry.json"
        self.row = dict(strategy_id="sample", strategy_version="1", install_id="original", stage="ACTIVE",
                        manifest_digest="a" * 64, execution_scope=dict(product="SPOT"),
                        order_timeline=dict(account="first", stream_id="original-stream", epoch=2))
        self.save()
        self.authorized = self.enterContext(patch.object(
            bridge, "_authorized_lane", return_value=(self.lane, self.control, dict(mode="PAPER"))))
        self.enterContext(patch.object(bridge, "_control", side_effect=self.native))
        self.calls = []
        self.epoch = 9007199254740993
        self.shared = False
        self.lost = False
        active, previous = bridge._saved_installations(self.lane)
        self.assertTrue(active["current"])
        self.assertNotIn("transition_blocked", active)
        self.assertFalse(previous["current"])
        self.assertNotIn("run_digest", previous)
        self.args = dict(strategy_id="sample", lane_id="test", operation="pause-strategy",
                         run_digest=active["run_digest"], command_id="desk-" + "b" * 32)

    def save(self):
        doc = dict(schema="myrmeon-paper-registry/1", entries={"sample": self.row},
                   history={"prior": dict(self.row, install_id="prior")})
        self.registry.write_text(json.dumps(doc))

    def read(self, **changes):
        return bridge.METHODS["paper.transition"]({**self.args, **changes})

    def native(self, *args, timeout):
        def param(name):
            return args[args.index(name) + 1] if name in args else None

        action = param("--action")
        command = param("--command-id")
        approval = param("--approval")
        request = json.loads(Path(param("--request")).read_text(encoding="utf-8"))
        self.assertEqual(param("--config"), str(self.control))
        self.assertEqual(param("--strategy"), "sample")
        self.calls.append(action)
        if action == "strategy-review":
            self.assertEqual(request["run"], bridge._paper_run(self.row))
            body = dict(strategy_id="sample", lifecycle_command_id=command, expected_auth_generation=5,
                        install_id="original", manifest_digest=self.row["manifest_digest"], service_epoch=self.epoch)
            gateway = request.get("gateway_approval_ref")
            if gateway:
                body["gateway_approval_ref"] = gateway
            reason = "READY"
            if self.shared and not gateway:
                reason = "RESUME_SEPARATE_GATEWAY_APPROVAL_REQUIRED"
            elif self.shared and not approval:
                reason = "RESUME_APPROVAL_REQUIRED"
            self.reviewed = body
            return dict(command_id=command, status="REVIEWED", reason=reason, request=body,
                        approved=reason == "READY", gateway_required=self.shared,
                        digest=bridge.sha256_text(bridge.canonical_json(body)))
        self.assertEqual(param("--expected-generation"), "5")
        self.assertEqual(request, self.reviewed)
        if self.lost:
            raise bridge.BridgeFault("ACCOUNT_COMMAND_TIMEOUT")
        if action == "pause-strategy":
            self.assertIsNone(approval)
            return dict(strategy="sample", command_id=command, status="PAUSE_PENDING", durable_ack=True)
        self.assertEqual(action, "resume-paused-strategy")
        self.assertEqual(approval, "human-review")
        return dict(strategy="sample", command_id=command, status="RESUME_LAUNCHED", service_epoch=self.epoch)

    def test_resumed_run_requires_current_verified_worker_and_new_writer(self):
        request = dict(service_epoch=3, writer_instance_id="next", target_auth_generation=4)
        self.row.update(stage="RESUMING_PAUSE", resume_verified=dict(worker_session=7),
                        resume_attempt=dict(request=request))
        self.save()
        confirmed = dict(self.row, stage="ACTIVE", active=True, generation=4,
                         order_timeline=dict(self.row["order_timeline"], resume_epoch=3, resume_writer="next"))

        def installation(row):
            with patch.object(bridge, "_control", return_value=dict(status="OK", strategies=[row])):
                return bridge._saved_installations(self.lane, self.control)[0]

        saved = bridge._saved_installations(self.lane)[0]
        for stale in (dict(confirmed, resume_verified=dict(worker_session=8)),
                      dict(confirmed, generation=3), dict(confirmed, order_timeline=self.row["order_timeline"])):
            self.assertEqual(installation(stale), saved)
        active = installation(confirmed)
        self.assertEqual(active["stage"], "ACTIVE")
        self.assertNotEqual(active["run_digest"], saved["run_digest"])
        self.assertEqual(active["run_digest"], bridge.sha256_text(bridge.canonical_json(bridge._paper_run(confirmed))))

    def test_pause_rechecks_the_run_and_service_before_dispatch(self):
        preview = self.read()
        self.assertEqual(preview["service_epoch"], str(self.epoch))
        self.assertEqual(self.calls, ["strategy-review"])
        self.row["order_timeline"]["account"] = "second"
        self.save()
        self.assertEqual(self.read(confirmed_digest=preview["digest"])["error"], "PAPER_INSTANCE_CHANGED")
        self.assertEqual(len(self.calls), 1)
        self.row["order_timeline"]["account"] = "first"
        self.save()
        self.epoch += 1
        self.assertEqual(self.read(confirmed_digest=preview["digest"])["error"], "PAPER_REVIEW_CHANGED")
        self.assertNotIn("pause-strategy", self.calls)
        final = self.read(confirmed_digest=self.read()["digest"])
        self.assertEqual(final["state"], "PAUSE_PENDING")
        self.assertEqual(self.calls.count("pause-strategy"), 1)

    def test_shared_resume_requires_separate_operator_approval_and_confirmation(self):
        self.shared = True
        self.row["stage"] = "PAUSED"
        self.save()
        self.args["operation"] = "resume-paused-strategy"
        preview = self.read()
        self.assertFalse(preview["approved"])
        gateway = preview["gateway_approval_ref"]
        self.assertTrue(gateway.startswith("gateway-"))
        self.assertIn(preview["digest"], preview["approval_command"])
        self.assertIn(gateway, preview["approval_command"])
        self.args["gateway_approval_ref"] = gateway
        self.assertEqual(self.read(confirmed_digest=preview["digest"])["error"], "RESUME_APPROVAL_REQUIRED")
        self.args["approval_ref"] = "human-review"
        reviewed = self.read()
        self.assertTrue(reviewed["approved"])
        self.assertTrue(all(c == "strategy-review" for c in self.calls))
        self.assertEqual(self.read(confirmed_digest=reviewed["digest"])["state"], "RESUME_LAUNCHED")
        self.assertEqual(self.calls.count("resume-paused-strategy"), 1)

    def test_wrong_mode_and_uncertain_reply_never_retry_or_resume_the_owner(self):
        self.authorized.return_value = (self.lane, self.control, dict(mode="LIVE_CONTROLLED"))
        self.assertEqual(self.read()["error"], "LANE_MODE_NOT_PAPER")
        self.assertEqual(self.calls, [])
        self.authorized.return_value = (self.lane, self.control, dict(mode="PAPER"))
        self.lost = True
        reply = self.read(confirmed_digest=self.read()["digest"])
        self.assertEqual(reply["error"], "PAPER_OUTCOME_UNCONFIRMED")
        self.assertEqual(reply["command_id"], self.args["command_id"])
        self.assertEqual(self.calls, ["strategy-review", "strategy-review", "pause-strategy"])


if __name__ == "__main__":
    unittest.main()
