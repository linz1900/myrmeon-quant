"""Offline native fault tails for two runs reusing one lane."""
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

with patch.object(sys, "path", [str(Path(__file__).resolve().parents[1]), *sys.path]):
    from fault_observations import MAX_FILES, MAX_ROWS, TAIL_BYTES, read_observations


def event(serial, **changes):
    observed = 1_770_000_000_000_000_000 + serial
    return dict(schema="myrmeon-fault-observation/1", event_id=f"7-{observed}-{serial}",
                observed_at_ns=observed, occurred_at_ns=None, source="JOURNAL",
                kind="JOURNAL_PROGRESS", phase="INTERRUPTED", reason="PG_COMMIT_FAILED",
                pid=7, mode="PAPER", scope="binance-BTCUSDT", logical_run="run-a",
                last_progress=None, order_disposition=None, evidence=None) | changes


def encode(*rows):
    return b"".join(b"\n" + json.dumps(row).encode() + b"\n" for row in rows)


class FaultObservations(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(TemporaryDirectory()))
        self.service = root / "status.faults.jsonl"
        self.journal = root / "journal-ready.faults.jsonl"

    def read(self, run="run-a", paths=None):
        return read_observations(paths if paths is not None else [self.service],
                                 mode="PAPER", scope="binance-BTCUSDT", logical_run=run)

    def test_reused_scope_and_shared_observers(self):
        a = event(1, evidence={"private": "not-for-renderer"})
        b = event(2, logical_run="run-b")
        supervisor = event(3, logical_run=None, source="SUPERVISOR", kind="COMPONENT_PROCESS",
                           phase="EXIT_OBSERVED", reason="PROCESS_ERROR_EXIT")
        reader = event(4, mode=None, logical_run=None, source="READER", kind="PUBLIC_FEED")
        journal = event(5, mode=None, scope=None, logical_run=None, kind="JOURNAL_SESSION")
        self.service.write_bytes(encode(a, b, supervisor, reader, event(6, mode="LIVE"),
                                        event(7, scope="other"), event(8, mode=None),
                                        event(9, logical_run=None, scope="other"),
                                        event(10, logical_run=None, mode="LIVE")))
        self.journal.write_bytes(encode(journal, reader))
        for expected in (a, b):
            page = self.read(expected["logical_run"], [self.service, self.journal])
            self.assertEqual(page["files_read"], 2)
            self.assertFalse(page["partial"])
            self.assertEqual([(r["event_id"], r["logical_run"], r["attribution"], r["observed_at_ns"])
                              for r in page["run"]],
                             [(expected["event_id"], expected["logical_run"], "RUN", str(expected["observed_at_ns"]))])
            self.assertEqual([(r["event_id"], r["logical_run"], r["attribution"]) for r in page["shared"]],
                             [(r["event_id"], None, "SHARED") for r in (journal, reader, supervisor)])
            self.assertNotIn("not-for-renderer", json.dumps(page))

    def test_missing_or_conflicting_identity_never_becomes_shared(self):
        missing = event(1)
        del missing["logical_run"]
        duplicate = json.dumps(event(2)).replace('"run-a"', '"run-a","logical_run":null')
        self.service.write_bytes(encode(missing, event(3), event(4, scope=" "), event(5, logical_run=""),
                                        event(6, observed_at_ns=True), event(7, schema="other"))
                                 + duplicate.encode() + b"\n" + encode(event(8)) + b'{"pending":')
        self.journal.write_bytes(encode(event(3, logical_run=None)))
        for paths in ([self.journal, self.service], [self.service, self.journal]):
            page = self.read(paths=paths)
            self.assertTrue(page["partial"])
            self.assertEqual(page["shared"], [])
            self.assertEqual([r["event_id"] for r in page["run"]], [event(8)["event_id"]])

    def test_bounded_tail_skips_suffix_and_keeps_shared_under_run_pressure(self):
        rows = encode(event(9, logical_run=None), *(event(i) for i in range(10, 11 + MAX_ROWS)),
                      *(event(100 + i, logical_run="run-b") for i in range(MAX_ROWS)))
        suffix = json.dumps(event(99)).encode() + b"\n" + rows
        self.service.write_bytes(b"broken" + suffix + b" " * (TAIL_BYTES - len(suffix)))
        page = self.read()
        self.assertTrue(page["partial"])
        self.assertEqual(len(page["run"]), MAX_ROWS)
        self.assertEqual(page["run"][0]["event_id"], event(10 + MAX_ROWS)["event_id"])
        self.assertEqual([r["event_id"] for r in page["shared"]], [event(9)["event_id"]])

    def test_invalid_inputs_and_unavailable_logs(self):
        for run in (None, "", " ", "x" * 161):
            with self.assertRaises(ValueError):
                self.read(run)
        with self.assertRaises(ValueError):
            self.read(paths=[str(self.service)])
        self.assertEqual(self.read(), {"run": [], "shared": [], "files_read": 0, "partial": True})
        self.service.write_bytes(encode(event(1)))
        page = self.read(paths=[self.journal] * MAX_FILES + [self.service])
        self.assertEqual(page["files_read"], 0)
        self.assertTrue(page["partial"])


class LaneDiagnostics(unittest.TestCase):
    def setUp(self):
        with patch.object(sys, "path", [str(Path(__file__).resolve().parents[1]), *sys.path]):
            import workbench_bridge as rpc
        self.rpc = rpc
        self.directory = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.control = self.directory / "control.json"
        self.control.write_text(json.dumps(dict(principal="owner", mode="PAPER", control_addr="unused")))
        self.config = self.directory / "service.json"
        self.data = dict(domain=dict(venue="binance", instrument="BTCUSDT"),
                         mode="PAPER", logical_run="run-a",
                         status_file=str(self.directory / "service-status.json"))
        self.config.write_text(json.dumps(self.data))
        self.enterContext(patch.object(rpc, "_lane_directory", return_value=self.directory))
        self.enterContext(patch.object(rpc, "_env", return_value=None))
        self.principal = self.enterContext(patch.object(rpc, "_require_lane_reader", return_value="owner"))
        self.params = dict(lane_id="test")

    def test_current_control_selects_run_and_shared_separately(self):
        (self.directory / "service-status.faults.jsonl").write_bytes(encode(
            event(1, source="SERVICE"), event(2, source="SERVICE", logical_run="run-b")))
        (self.directory / "journal-ready.faults.jsonl").write_bytes(encode(
            event(3, logical_run=None, mode=None, scope=None)))
        for run in ("run-a", "run-b"):
            self.config.write_text(json.dumps(dict(self.data, logical_run=run)))
            data = self.rpc.METHODS["lanes.faults"](self.params)
            self.assertEqual([row["logical_run"] for row in data["run"]], [run])
            self.assertEqual([row["attribution"] for row in data["shared"]], ["SHARED"])
            self.assertTrue(data["partial"])
            self.assertNotIn(str(self.directory), str(data))

    def test_no_override_foreign_principal_or_external_status(self):
        with self.assertRaises(self.rpc.BridgeFault):
            self.rpc.lanes_faults(dict(self.params, logical_run="run-b"))
        self.principal.return_value = "other"
        with self.assertRaises(self.rpc.BridgeFault):
            self.rpc.lanes_faults(self.params)
        self.principal.return_value = "owner"
        self.config.write_text(json.dumps(dict(self.data, status_file=str(self.directory.parent / "status"))))
        with self.assertRaises(self.rpc.BridgeFault):
            self.rpc.lanes_faults(self.params)

    def test_changed_config_after_tail_read(self):
        def replace(*args, **kwargs):
            self.config.write_text(json.dumps(dict(self.data, logical_run="run-b")))
            return {}
        with patch("fault_observations.read_observations", side_effect=replace):
            with self.assertRaises(self.rpc.BridgeFault):
                self.rpc.lanes_faults(self.params)


if __name__ == "__main__":
    unittest.main()
