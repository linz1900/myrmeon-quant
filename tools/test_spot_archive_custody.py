"""Negative controls for the synthetic Spot custodian before Service launch."""
from copy import deepcopy
import json
from pathlib import Path
import socket
import tempfile
import time
import unittest
from unittest.mock import Mock

from spot_archive_custody import canonical, digest, journal_prefix, retain, retain_gateway
from spot_receipt_depth import receipt_depth


class CustodyTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / "parent.json"
        self.bundle = dict(schema="myrmeon-rv1-retained/1", at=1, funding={"cash": "10"},
                           origins=[dict(native=701), dict(native=702)])
        self.raw = canonical(self.bundle).encode()
        self.witness = retain_gateway(self.path, self.raw, digest(self.bundle))

    def test_controlled_depth_is_clocked_at_send_after_delayed_start(self):
        template = self.path.with_name("wire.jsonl")
        snapshot = dict(lastUpdateId=100, bids=[["100", "1"]], asks=[["101", "1"]])
        delta = dict(e="depthUpdate", s="BTCUSDT", b=snapshot["bids"], a=snapshot["asks"])
        old = time.time_ns() // 1_000_000 - 10_000
        rows = [snapshot] + [dict(delta, U=101+i, u=101+i, E=old+i*250) for i in range(2)]
        raw = b"".join(canonical(row).encode() + b"\n" for row in rows)
        template.write_bytes(raw)
        config = dict(dataset=str(template), feed_mode="wire", wire_protocol="binance-spot",
                      interval_ms=250, instrument="BTCUSDT", authorized_scope="data:controlled:read",
                      market_policy={"cut_deadline_ns": 5_000_000_000})
        with receipt_depth(template.parent, config) as reader:
            host, port = reader["wire_loopback_addr"].split(":")
            self.assertEqual(host, "127.0.0.1")
            self.assertEqual(reader["market_policy"], config["market_policy"])
            self.assertNotIn("dataset", reader)
            before = time.time_ns() // 1_000_000
            with socket.create_connection((host, int(port)), timeout=3) as client, client.makefile("rb") as stream:
                self.assertEqual(stream.readline(), canonical(snapshot).encode() + b"\n")
                first, second = json.loads(stream.readline()), json.loads(stream.readline())
                after = time.time_ns() // 1_000_000
                self.assertTrue(before <= first["E"] < second["E"] <= after)
                self.assertGreaterEqual(second["E"] - first["E"], 240)
                for frame, original in zip([first, second], rows[1:], strict=True):
                    self.assertGreater(frame["E"] - original["E"], 5000)
                    self.assertEqual(dict(frame, E=original["E"]), original)
        self.assertEqual(template.read_bytes(), raw)
        with self.assertRaisesRegex(ValueError, "isolated"):
            with receipt_depth(template.parent, dict(config, wire_public_ws="OFFICIAL")):
                self.fail("unexpected public source")
        rows[-1]["u"] += 1
        template.write_bytes(b"".join(canonical(row).encode() + b"\n" for row in rows))
        with self.assertRaisesRegex(ValueError, "incomplete"):
            with receipt_depth(template.parent, config):
                self.fail("unexpected gap")

    def test_parent_pin_survives_changed_file_and_adjacent_digest(self):
        changed = dict(self.bundle, origins=[dict(native=701), dict(native=704)])
        self.path.write_bytes(canonical(changed).encode())
        self.path.with_suffix(".sha256").write_text(digest(changed), encoding="ascii")
        with self.assertRaisesRegex(AssertionError, "retained bytes"):
            self.witness.read()
        with self.assertRaises(FileExistsError):
            retain_gateway(self.path, self.raw, digest(self.bundle))
        with self.assertRaisesRegex(AssertionError, "writer marker"):
            retain_gateway(self.path.with_name("other"), self.raw, digest(changed))

    def test_closed_overlap_cannot_extend_the_original_proof(self):
        events = [dict(type="ORDER_INSTALLED", event_id="a"), dict(type="ORDER_ACKNOWLEDGED", event_id="b")]
        before = canonical(dict(events=events)).encode()
        mark = dict(kind="JOURNAL", sequence=2, event="b", journal=digest(events))
        witness = retain(self.path.with_name("prefix"), before, mark, self.bundle["funding"], self.bundle["origins"])
        self.assertTrue(witness.compare_closed(events, final=True).closed)
        with self.assertRaisesRegex(AssertionError, "economic change"):
            witness.compare_closed(events + [dict(type="DECISION_ACCEPTED")], final=True)
        longer = events + [dict(type="CAPITAL_MANAGEMENT_INSTALLED")]
        witness.compare_closed(longer, final=False)
        self.assertEqual(witness.path.read_bytes(), before)
        with self.assertRaisesRegex(AssertionError, "economic change"):
            witness.compare_closed(longer, final=True)
        for changed in (events[:1], [dict(events[0], event_id="other"), events[1]]):
            with self.assertRaisesRegex(AssertionError, "prefix differs"):
                witness.compare_closed(changed, final=False)

    def test_single_snapshot_checks_rows_against_the_watermark(self):
        db = Mock()
        def issue(seq):
            payload = dict(observation=seq)
            identity = dict(schema="myrmeon-domain-event/2", stream_epoch=1, sequence=seq, domain_id="test",
                            type="TRANSPORT_INSTALLED", order_ref=None, attempt_ref=None, fill_ref=None,
                            financial_revision=seq, payload_digest=digest(payload))
            return dict(identity, payload=payload, event_id=digest(identity), logical_run="run", auth_generation=1)

        event, other = issue(1), issue(2)
        first = (1, 1, event["event_id"], event["type"], event, "run", 1, 1, 2, other["event_id"])
        last = (1, 2, other["event_id"], other["type"], other, "run", 1, 2, 2, other["event_id"])
        rows = db.cursor.return_value.fetchall
        rows.return_value = [first, last]
        self.assertEqual(journal_prefix(db, "domain:test"), [event, other])
        for altered in ([], [first], [last, last], [last, first], [first, (*last[:-1], "a")]):
            rows.return_value = altered
            with self.subTest(rows=altered), self.assertRaises(AssertionError):
                journal_prefix(db, "domain:test")
        rows.return_value = [first, last]
        with self.assertRaises(AssertionError):
            journal_prefix(db, "domain:another")
        # Change an intermediate event while preserving both copies of the old event ID.
        for changed, reason in [(dict(event, payload={"observation": 99}), "payload digest"),
                                (dict(event, financial_revision=99), "event identity")]:
            rows.return_value = [(*first[:4], changed, "run", 1, changed["financial_revision"], *first[-2:]), last]
            with self.subTest(reason=reason), self.assertRaisesRegex(AssertionError, reason):
                journal_prefix(db, "domain:test")

    def test_repinning_a_partial_window_cannot_restore_coverage(self):
        wallet = dict(uid=7819, openOrdersComplete=True, openOrderCount=0, nextCursor=None, updateTime=3)
        symbols = {s: dict(allOrders=[], myTrades=[]) for s in ("BTCUSDT", "ETHUSDT")}
        scope = dict(account="synthetic", native_account_uid=7819, product="SPOT", venue="binance")
        statement = dict(scope=scope, from_id=0, through_ms=3, symbols=symbols)
        observations = [dict(wallet=dict(wallet, updateTime=2), opens=[], statement=None),
                        dict(wallet=wallet, opens=[], statement=statement)]
        cuts = [dict(sequence=i, wallet=digest(row["wallet"]), opens=digest([]),
                     history=digest(statement) if i == 2 else None)
                for i, row in enumerate(observations, 1)]
        cuts[-1]["origins"] = [dict(body=row) for row in self.bundle["origins"]]
        archive = dict(funding=dict(body=self.bundle["funding"]), cuts=cuts)
        proof = json.loads(self.witness.launch(archive, observations))
        self.assertEqual(proof["archive"], digest(archive))
        for changes in [dict(from_id=1), dict(through_ms=2), dict(scope=dict(scope, native_account_uid=7)),
                        dict(symbols={"BTCUSDT": symbols["BTCUSDT"]})]:
            altered = deepcopy(archive)
            changed = dict(statement, **changes)
            altered["cuts"][-1]["history"] = digest(changed)
            rows = [observations[0], dict(observations[1], statement=changed)]
            with self.subTest(changes=changes), self.assertRaises(AssertionError):
                self.witness.launch(altered, rows)
        cuts[-1]["origins"][1]["body"] = dict(native=704)
        with self.assertRaisesRegex(AssertionError, "pre-loss"):
            self.witness.launch(archive, observations)


if __name__ == "__main__":
    unittest.main()
