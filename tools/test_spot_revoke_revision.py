"""The stopped Worker status may follow a revoke by verified idle decisions only."""
from copy import deepcopy
import unittest

from spot_receipt_revoke import verify_revoke_revision
from test_spot_archive_tail import idle, recorded


class RevokeRevisionTests(unittest.TestCase):
    def setUp(self):
        self.revoke = recorded(dict(schema="myrmeon-domain-event/2", stream_epoch=1, sequence=161,
                                    domain_id="test", logical_run="one", auth_generation=1,
                                    type="CAPITAL_MANAGEMENT_INSTALLED", financial_revision=155,
                                    strategy_instance=None, order_ref=None, attempt_ref=None, fill_ref=None,
                                    payload=dict(command=dict(action="REVOKE"))))
        self.prefix = [None] * 159 + [dict(sequence=160, financial_revision=154), self.revoke]
        a = idle(self.revoke, "A", [dict(kind="NO_ORDER")])
        self.events = [*self.prefix, a, idle(a, "B", [])]

    def test_exact_revoke_and_later_idle_status(self):
        verify_revoke_revision(self.prefix, self.revoke, 154, 155)
        verify_revoke_revision(self.events, self.revoke, 154, 157)

    def test_status_must_equal_the_durable_end(self):
        for prior, status in ((155, 157), (154, 155), (154, 156), (154, 158)):
            with self.subTest(prior=prior, status=status), self.assertRaises(AssertionError):
                verify_revoke_revision(self.events, self.revoke, prior, status)
        self.prefix[-2]["financial_revision"] -= 1
        with self.assertRaises(AssertionError):
            verify_revoke_revision(self.prefix, self.revoke, 153, 155)

    def test_economic_tail_cannot_explain_the_revision_gap(self):
        for name in ("orders", "cancellations", "other owner", "bad sequence", "another revoke"):
            rows = deepcopy(self.events)
            first = rows[-2]
            if name == "other owner":
                first = idle(self.revoke, "C", [])
            elif name == "bad sequence":
                first["sequence"] += 1
            elif name == "another revoke":
                first["type"] = "CAPITAL_MANAGEMENT_INSTALLED"
            else:
                first["payload"][name] = ["unexpected"]
            rows[-2] = recorded(first)
            with self.subTest(name=name), self.assertRaises(AssertionError):
                verify_revoke_revision(rows, self.revoke, 154, 157)


if __name__ == "__main__":
    unittest.main()
