"""Synthetic Paper profiles only. Never start a service, load credentials or call a venue."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import myrmeon_mcp_paper_lifecycle as life
from myrmeon_mcp_ledger import atomic_write_text, canonical_json, sha256_text

ROOT = Path(__file__).resolve().parents[2]


class Lifecycle(unittest.TestCase):
    def test_recovery_reasons_remain_specific(self):
        for reason in ("RESUME_RECONCILED_EXCLUSIVE_LANE_REQUIRED","RESUME_RECOVERY_REQUIRED"):
            with self.assertRaisesRegex(ValueError, "^" + reason + "$"):
                life._checked(dict(available=False, error=reason))
        with self.assertRaisesRegex(ValueError, "^PAPER_ACTION_REFUSED$"):
            life._checked(dict(available=False, error="not a public error"))

    def setUp(self):
        self.base = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.lane = self.base / "paper"
        self.lane.mkdir()
        self.owner = "fixture"
        self.control = self.lane / "control.json"
        self.bin = self.base / "bin" / "myrmeon-supervisor.exe"
        self.bin.parent.mkdir()
        self.bin.touch()
        self.authorize = Mock()
        self.server = SimpleNamespace(ROOT=ROOT, DATA_ROOT=self.base, STATE_DIR=self.base / "state",
             PRINCIPAL=self.owner, CONTROL_CONFIG=self.control, GRANT_FILE=self.base / "grants.json",
             CONTROL_BIN=self.bin.with_name("myrmeon-control.exe"), SUPERVISOR_BIN=self.bin,
             FACADE=SimpleNamespace(_authorize=self.authorize))
        self.server.GRANT_FILE.write_text(json.dumps(
            dict(schema="myrmeon-mcp-grants/1", principal=self.owner, grants=[])))
        self.cfg = dict(mode="PAPER", scope="fixture", control_addr="127.0.0.1:4212",
                        principal=self.owner, timeline="fixture", control_token="synthetic")
        self.service = dict(mode="PAPER", bind=self.cfg["control_addr"], timeline="fixture",
            venue=dict(addr="127.0.0.1:4213", token="synthetic"), control_token="synthetic",
            strategy_management=dict(principal=self.owner, managed_strategies=["alpha"]),
            status_file=str(self.lane / "service-status.json"))
        self.save("control", self.cfg)
        self.save("service", self.service)
        self.save("venue", dict(bind="127.0.0.1:4213", timeline="fixture", token="synthetic"))
        self.save("reader", {})
        self.save("journal", {})
        components = {}
        for key, binary in dict(reader="reader", venue="sim-venue", journal="journal",
                                service="trading-service").items():
            components[key] = dict(program=str(self.bin.with_name("myrmeon-" + binary + ".exe")),
                config=str(self.lane / (key + ".json")), log=str(self.lane / (key + ".log")))
        self.supervisor = dict(self.cfg, schema="myrmeon-supervised-lane/1", product_lane=True,
                components=components, scenario=[], work_dir=str(self.lane),
                report_path=str(self.lane / "supervisor-report.json"))
        self.save("supervisor", self.supervisor)
        self.report = dict(schema="myrmeon-lane-status/1", mode="PAPER", scope="fixture",
                           launch_id="original", state="READY")
        self.row = dict(strategy_id="alpha", stage="ACTIVE", strategy_version="3", install_id="original",
                        manifest_digest="a" * 64, execution_scope=dict(product="SPOT"),
                        order_timeline=dict(stream="original"))
        self.sent = []
        self.registry()

    def save(self, key, obj):
        atomic_write_text(self.lane / (key + ".json"), canonical_json(obj))

    def registry(self):
        self.save("service-status.paper-registry", dict(schema="myrmeon-paper-registry/1",
                                                       entries=dict(alpha=self.row)))

    def test_isolated_worker_and_exact_process(self):
        args = dict(request_id="process")
        def call(**extra):
            return life.call(self.server, life.SHUTDOWN, {**args, **extra})

        self.save("supervisor-report", self.report)
        review = call()
        self.assertNotIn("original", str(review))
        self.assertNotIn(str(self.base), str(review))
        self.assertEqual(call(), review)
        self.assertFalse((self.lane / "supervisor-shutdown.json").exists())
        self.save("supervisor-report", dict(self.report, launch_id="replacement"))
        with self.assertRaisesRegex(ValueError, "PAPER_INSTANCE_CHANGED"):
            call(confirmed_digest=review["digest"])
        self.assertFalse((self.lane / "supervisor-shutdown.json").exists())
        self.save("supervisor-report", self.report)
        from concurrent.futures import ThreadPoolExecutor
        import time
        path = self.lane / "supervisor-shutdown.json"
        with ThreadPoolExecutor(max_workers=1) as executor:
            pending = executor.submit(call, confirmed_digest=review["digest"])
            for _ in range(200):
                if path.exists() or pending.done():
                    break
                time.sleep(.05)
            self.assertEqual(json.loads(path.read_text()), dict(launch_id="original", command_id=review["command_id"]))
            self.save("supervisor-report", dict(self.report, state="EXITED", shutdown_command_id=review["command_id"]))
            self.assertEqual(pending.result()["state"], "EXITED")
        path.unlink()
        self.save("supervisor-report", dict(self.report, launch_id="another"))
        self.assertTrue(call(confirmed_digest=review["digest"])["replayed"])
        self.assertFalse(path.exists())
        with self.assertRaisesRegex(ValueError, "PAPER_REQUEST_CONFLICT"):
            life.call(self.server, life.START, args)

    def test_shutdown_refusal_replayed_after_reconnect_then_new_request(self):
        from concurrent.futures import ThreadPoolExecutor
        import time

        path = self.lane / "supervisor-shutdown.json"
        self.save("supervisor-report", self.report)
        code = "DURABLE_LANE_STOP_AND_SETTLEMENT_REQUIRED"
        for request_id in ("no-stop", "after-stop"):
            args = dict(request_id=request_id)
            review = life.call(self.server, life.SHUTDOWN, args)
            args.update(confirmed_digest=review["digest"])
            with ThreadPoolExecutor(max_workers=1) as executor:
                pending = executor.submit(life.call, self.server, life.SHUTDOWN, args)
                for _ in range(200):
                    if path.exists() or pending.done():
                        break
                    time.sleep(.05)
                self.assertEqual(json.loads(path.read_text()),
                                 dict(launch_id="original", command_id=review["command_id"]))
                if request_id == "no-stop":
                    self.save("supervisor-report", dict(self.report, shutdown_command_id=review["command_id"],
                                                         shutdown_active=False, shutdown_reason=code))
                    with self.assertRaisesRegex(ValueError, "^" + code + "$"):
                        pending.result()
                    path.unlink()
                    # Each call launches a new helper. Remove the transient native evidence before replay.
                    self.save("supervisor-report", self.report)
                    with self.assertRaisesRegex(ValueError, "^" + code + "$"):
                        life.call(self.server, life.SHUTDOWN, args)
                    self.assertFalse(path.exists())
                else:
                    self.save("supervisor-report", dict(self.report, state="EXITED", shutdown_active=True,
                                                         shutdown_command_id=review["command_id"]))
                    self.assertEqual(pending.result()["state"], "EXITED")

    def test_uncertain_or_foreign_shutdown_never_retries(self):
        path = self.lane / "supervisor-shutdown.json"
        for index, change in enumerate((None, {"launch_id": "replacement"}, {"shutdown_active": True},
                                        {"state": "SHUTDOWN_UNCONFIRMED"}, {"scope": "other"})):
            with self.subTest(change=change), self.implementation() as invoke:
                self.save("supervisor-report", self.report)
                args = dict(request_id=f"uncertain-{index}")
                review = invoke(life.SHUTDOWN, args)
                args.update(confirmed_digest=review["digest"])
                def disconnect(_):
                    if change is None:
                        (self.lane / "supervisor-report.json").unlink()
                    else:
                        response = dict(self.report, shutdown_active=False, shutdown_command_id=review["command_id"],
                                        shutdown_reason="CURRENT_DURABLE_STOP_REQUIRED")
                        self.save("supervisor-report", {**response, **change})
                with patch("time.sleep", side_effect=disconnect):
                    with self.assertRaisesRegex(ValueError, "^PAPER_OUTCOME_UNCONFIRMED$"):
                        invoke(life.SHUTDOWN, args)
                path.unlink()
                self.save("supervisor-report", self.report)
                with self.assertRaisesRegex(ValueError, "^PAPER_OUTCOME_UNCONFIRMED$"):
                    invoke(life.SHUTDOWN, args)
                self.assertFalse(path.exists())

    def test_reject_mode_principal_adapter_and_unsafe_input(self):
        for bad in [{"mode": "LIVE"}, {"mode": "LIVE_CONTROLLED"}, {"principal": "other"}]:
            self.save("control", {**self.cfg, **bad})
            with self.assertRaisesRegex(ValueError, "^PAPER_ONLY$"):
                life.call(self.server, life.START, dict(request_id="bad"))
        self.save("control", self.cfg)
        self.save("service", dict(self.service, venue=dict(adapter="foreign")))
        with self.assertRaisesRegex(ValueError, "^PAPER_ONLY$"):
            life.call(self.server, life.START, dict(request_id="bad"))
        for args in [{}, dict(request_id="wrong", lane_id="other"), dict(request_id="../foreign")]:
            with self.assertRaisesRegex(ValueError, "PAPER_REQUEST_INVALID"):
                life.call(self.server, life.START, args)

    @contextmanager
    def implementation(self):
        # Limit the desktop import's diagnostics and paths to this fixture.
        with patch.dict(os.environ, MYRMEON_DESKTOP_LOG_DIR=str(self.base),
                        MYRMEON_DATA_ROOT=str(self.base), MYRMEON_DESKTOP_ROOT=str(ROOT),
                        MYRMEON_MCP_CONTROL_CONFIG=str(self.control),
                        MYRMEON_MCP_SUPERVISOR_BIN=str(self.bin),
                        MYRMEON_MCP_GRANT_FILE=str(self.server.GRANT_FILE),
                        MYRMEON_MCP_PRINCIPAL=self.owner), patch.object(sys, "path", [str(ROOT / "desktop/bridge"), *sys.path]):
            stderr = sys.stderr
            try:
                import workbench_bridge as bridge
            finally:
                if stderr is not sys.stderr:
                    sys.stderr._stream.close()
                    sys.stderr = stderr
            def invoke(name, args):
                return life._run(bridge, name, args, self.control, self.owner, self.bin,
                                 self.base / "state", self.authorize)
            with patch.object(bridge, "_control", side_effect=self.native):
                yield invoke

    def native(self, *args, timeout):
        def param(key):
            return args[args.index(key)+1] if key in args else None
        action = param("--action")
        command = param("--command-id")
        if action == "strategy-review":
            request = dict(strategy_id="alpha", lifecycle_command_id=command, expected_auth_generation=5,
                           install_id=self.row["install_id"], manifest_digest=self.row["manifest_digest"],
                           service_epoch=8)
            approved = self.row["stage"] != "PAUSED" or param("--approval") == "operator"
            return dict(command_id=command, status="REVIEWED", reason="READY" if approved else "RESUME_APPROVAL_REQUIRED",
                        request=request, approved=approved, digest=sha256_text(canonical_json(request)))
        self.sent.append((command, action))
        if getattr(self, "reject", None):
            return {**dict(command_id=command, type="CONTROL_RESULT", status="REJECTED"), **self.reject}
        if getattr(self, "lose", False):
            raise OSError("synthetic lost reply")
        return dict(strategy="alpha", command_id=command, durable_ack=True, service_epoch=8,
                    status="PAUSE_PENDING" if action == "pause-strategy" else "RESUME_LAUNCHED")

    def test_transition_approval_changed_install_and_replay(self):
        with self.implementation() as invoke:
            pause = dict(request_id="pause", strategy_id="alpha")
            digest = invoke(life.PAUSE, pause)["digest"]
            confirmed = dict(pause, confirmed_digest=digest)
            self.row.update(install_id="other")
            self.registry()
            with self.assertRaisesRegex(ValueError, "PAPER_INSTANCE_CHANGED"):
                invoke(life.PAUSE, confirmed)
            self.assertFalse(self.sent)
            self.row.update(install_id="original")
            self.registry()
            self.assertEqual(invoke(life.PAUSE, confirmed)["state"], "PAUSE_PENDING")
            self.row.update(stage="PAUSED")
            self.registry()
            self.assertTrue(invoke(life.PAUSE, confirmed)["replayed"])
            resume = dict(request_id="resume", strategy_id="alpha")
            review = invoke(life.RESUME, resume)
            self.assertFalse(review["approved"])
            resume.update(confirmed_digest=review["digest"])
            with self.assertRaisesRegex(ValueError, "RESUME_APPROVAL_REQUIRED"):
                invoke(life.RESUME, resume)
            self.assertEqual(len(self.sent), 1)
            resume.update(approval_ref="operator")
            self.assertEqual(invoke(life.RESUME, resume)["state"], "RESUME_LAUNCHED")
            self.assertTrue(invoke(life.RESUME, resume)["replayed"])
            self.assertEqual(len(self.sent), 2)

    def test_matched_rejections_replay_and_mismatches_stay_unconfirmed(self):
        cases = [
            (life.PAUSE, dict(reason="PAUSE_LANE_UNAVAILABLE"), "PAUSE_LANE_UNAVAILABLE"),
            (life.RESUME, dict(reason="RESUME_PAUSED_OWNER_REQUIRED"), "RESUME_PAUSED_OWNER_REQUIRED"),
            (life.RESUME, dict(reason="private diagnostic"), "PAPER_ACTION_REFUSED"),
            (life.PAUSE, dict(reason="PAUSE_TARGET_MISMATCH", strategy="foreign"), None),
            (life.RESUME, dict(reason="RESUME_RECOVERY_REQUIRED", command_id="foreign"), None),
            (life.RESUME, dict(reason="RESUME_RECOVERY_REQUIRED", service_epoch=9), None),
            (life.PAUSE, dict(reason="IDEMPOTENCY_CONFLICT"), None),
            (life.PAUSE, dict(reason="PAUSE_LANE_UNAVAILABLE", type="OTHER"), None),
        ]
        with self.implementation() as invoke:
            for index, (name, rejection, expected) in enumerate(cases):
                with self.subTest(name=name, rejection=rejection):
                    self.row["stage"] = "PAUSED" if name == life.RESUME else "ACTIVE"
                    self.registry()
                    self.reject = rejection
                    args = dict(request_id=f"case-{index}", strategy_id="alpha")
                    args.update(confirmed_digest=invoke(name, args)["digest"])
                    if name == life.RESUME:
                        args.update(approval_ref="operator")
                    for _ in range(2):
                        with self.assertRaisesRegex(ValueError, "^" + (expected or "PAPER_OUTCOME_UNCONFIRMED") + "$"):
                            invoke(name, args)
                    self.assertEqual(len(self.sent), index + 1)
                    key = life._hash([self.owner, args["request_id"]])
                    path = self.base / "state" / "paper-lifecycle" / (key + ".json")
                    self.assertEqual("receipt" in json.loads(path.read_text()), expected is not None)
                    self.assertNotIn("private diagnostic", path.read_text())

    def test_lost_reply_never_resends(self):
        with self.implementation() as invoke:
            args = dict(request_id="lost", strategy_id="alpha")
            args.update(confirmed_digest=invoke(life.PAUSE, args)["digest"])
            self.lose = True
            for _ in range(2):
                with self.assertRaisesRegex(ValueError, "PAPER_OUTCOME_UNCONFIRMED"):
                    invoke(life.PAUSE, args)
            self.assertEqual(len(self.sent), 1)

    def test_start_rechecks_grant_and_config_before_launch(self):
        with self.implementation() as invoke, patch("subprocess.Popen") as launch:
            args = dict(request_id="start")
            args.update(confirmed_digest=invoke(life.START, args)["digest"])
            self.authorize.side_effect = [None, ValueError("PERMISSION_DENIED")]
            with self.assertRaisesRegex(ValueError, "PERMISSION_DENIED"):
                invoke(life.START, args)
            launch.assert_not_called()
            self.authorize.side_effect = None
            self.assertEqual(invoke(life.START, args)["state"], "START_REQUESTED")
            self.assertTrue(invoke(life.START, args)["replayed"])
            launch.assert_called_once()
            self.supervisor["components"]["service"]["program"] = str(self.bin)
            self.save("supervisor", self.supervisor)
            with self.assertRaisesRegex(ValueError, "PAPER_SUPERVISOR_INVALID"):
                invoke(life.START, dict(request_id="invalid-launch"))


if __name__ == "__main__":
    unittest.main()
