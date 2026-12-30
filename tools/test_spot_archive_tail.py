"""Closed-Journal overlap controls. No processes, sockets or database."""
from copy import deepcopy
import json
import unittest
from unittest.mock import Mock

from check_desk_receipt_replay import archive_inputs
from spot_archive_custody import IDENTITY, Retained, canonical, commitment, digest
from test_desk_receipt_replay import fixture


def recorded(event):
    event["payload_digest"] = digest(event["payload"])
    event["event_id"] = digest({key: event[key] for key in IDENTITY})
    return event


def idle(previous, name, actions):
    seq, revision = previous["sequence"] + 1, previous["financial_revision"] + 1
    key = dict(strategy_id=name, predecessor_revision=revision - 1, decision_slot=seq)
    proposal = dict(schema="myrmeon-decision-proposal/1", decision_key=key, actions=actions,
                    strategy_instance=name, logical_run=previous["logical_run"],
                    auth_generation=previous["auth_generation"], payload_digest=digest(actions))
    receipt = dict(schema="myrmeon-decision-receipt/1", decision_key=digest(key),
                   disposition=dict(disposition="ACCEPTED", code=None), order_refs=[],
                   accepted_cursor=seq, economic_revision=revision)
    payload = dict(original_proposal=proposal, decision_key=digest(key),
                   payload_digest=proposal["payload_digest"], actions=0, orders=[], receipt=receipt)
    return recorded(dict(previous, sequence=seq, financial_revision=revision, type="DECISION_ACCEPTED",
                         order_ref=None, attempt_ref=None, fill_ref=None, strategy_instance=name, payload=payload))


class TailTests(unittest.TestCase):
    def setUp(self):
        # Use the three-ACK observer shape. Only the last retained event and the
        # unretained suffix matter to compare_closed after the source capture.
        data, opens = fixture(3, allocate=False)
        data["funding"]["schema"] = "myrmeon-spot-funding/2"
        self.archive, self.cuts, _ = archive_inputs(data, opens)
        ack = recorded(dict(schema="myrmeon-domain-event/2", domain_id="desk", stream_epoch=1,
                            sequence=1, type="ORDER_ACKNOWLEDGED", logical_run="one", auth_generation=1,
                            order_ref="B", attempt_ref="attempt", fill_ref=None, financial_revision=15,
                            strategy_instance="B", payload=dict(report=data["origins"][0]["ack"])))
        data["events"] = [ack]
        mark = dict(kind="JOURNAL", stream="domain:desk", epoch=1, sequence=1,
                    event=ack["event_id"], journal=digest([ack]))
        path = Mock()
        path.read_bytes.return_value = canonical(data).encode()
        self.source = Retained(path, digest(data), canonical(mark), commitment(mark, data["funding"], data["origins"]))
        self.prefix = [ack, idle(ack, "A", [])]
        self.last = idle(self.prefix[-1], "B", [dict(kind="NO_ORDER")])

    def test_idle_suffix_does_not_extend_the_launch_record(self):
        for events in (self.prefix, [*self.prefix, self.last]):
            closed = self.source.compare_closed(events, final=True)
            proof = json.loads(closed.launch(self.archive, self.cuts))
            self.assertEqual(1, proof["predecessor"]["sequence"])
            self.assertEqual(self.source.origin, proof["origin"])
        self.assertFalse(self.source.closed)

    def test_order_or_cancel_can_be_admitted_before_installation(self):
        # No ORDER_INSTALLED or ORDER_TERMINAL is required to make a tail unsafe.
        order = dict(logical_order_id="new", reserved_cash="5.25525")
        for field, changed in (
                ("payload", dict(orders=["new"], actions=1)),
                ("payload", dict(cancellations=[dict(target="B")])),
                ("receipt", dict(order_refs=[order])),
                ("original_proposal", dict(actions=[dict(kind="CANCEL", target="B")])),
                ("original_proposal", dict(actions=[dict(kind="PLACE_NATIVE")])),
                ("payload", dict(orders=None)),
                ("payload", dict(receipt=None)),
                ("payload", dict(actions=False)),
                ("event", dict(order_ref="B")),
                ("event", dict(attempt_ref="attempt")),
                ("event", dict(fill_ref="fill"))):
            row = deepcopy(self.last)
            body = row["payload"]
            target = row if field == "event" else body if field == "payload" else body[field]
            target.update(changed)
            with self.subTest(field=field, changed=changed), self.assertRaisesRegex(AssertionError, "economic change"):
                self.source.compare_closed([*self.prefix, recorded(row)], final=True)

    def test_unsupported_tail_cannot_be_promoted_to_closed(self):
        for kind, payload in (("PERSONAL_REQUEST_CHANGED", dict(request="ADMITTED", approved=dict(reserved_cash="5.25525"))),
                              ("RECOVERY_OBSERVED", dict(disposition="FILL_PENDING")),
                              ("CAPITAL_MANAGEMENT_INSTALLED", dict(command=dict(action="REVOKE"))),
                              ("RESERVATION_RELEASED", {}), ("TRANSPORT_INSTALLED", {}),
                              ("RECONCILIATION_INSTALLED", {}), ("CONFLICT_OBSERVED", {}),
                              ("ORDER_ACKNOWLEDGED", {}), ("ORDER_TERMINAL", {}), ("FILL_APPLIED", {}),
                              ("UNKNOWN_FUTURE_EVENT", {})):
            row = recorded(dict(self.last, type=kind, payload=payload))
            with self.subTest(kind=kind), self.assertRaisesRegex(AssertionError, "economic change"):
                self.source.compare_closed([*self.prefix, row], final=True)
        partial = self.source.compare_closed([*self.prefix, row], final=False)
        with self.assertRaisesRegex(AssertionError, "unconfirmed final Journal"):
            partial.launch(self.archive, self.cuts)

    def test_repinning_a_crossed_writer_or_receipt_does_not_certify_an_idle_tail(self):
        for field, value in (("domain_id", "other"), ("stream_epoch", 2), ("logical_run", "other"),
                             ("auth_generation", 2), ("sequence", 4), ("financial_revision", 22)):
            other = recorded(dict(self.last, **{field: value}))
            with self.subTest(field=field), self.assertRaisesRegex(AssertionError, "Journal sequence or writer"):
                self.source.compare_closed([*self.prefix, other], final=True)
        for field, value in (("accepted_cursor", 4), ("economic_revision", 18), ("decision_key", "sibling")):
            other = deepcopy(self.last)
            other["payload"]["receipt"][field] = value
            with self.subTest(field=field), self.assertRaisesRegex(AssertionError, "proposal or receipt"):
                self.source.compare_closed([*self.prefix, recorded(other)], final=True)
        for field in ("strategy_instance", "logical_run", "auth_generation", "payload_digest"):
            other = deepcopy(self.last)
            del other["payload"]["original_proposal"][field]
            with self.subTest(field=field), self.assertRaisesRegex(AssertionError, "proposal or receipt"):
                self.source.compare_closed([*self.prefix, recorded(other)], final=True)
        for field in ("event_id", "payload_digest"):
            with self.subTest(field=field), self.assertRaisesRegex(AssertionError, "decision event"):
                self.source.compare_closed([*self.prefix, dict(self.last, **{field: "stale"})], final=True)


if __name__ == "__main__":
    unittest.main()
