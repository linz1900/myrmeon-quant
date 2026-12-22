"""Breaking-upgrade rejection checks. Run python -B tests/migration_preflight.py.

Launcher tests use the checkout's Python entry points with an in-memory
inspect-live response. They cannot verify Rust parsing, durable authorization
or venue behavior. The independent evidence checks model a read-only review
of supplied observations. They do not discover accounts or grant authority.
"""
from dataclasses import dataclass, replace
from hashlib import sha256
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "release/runtime"))
import Myrmeon as cli


def digest(service):
    # Only ASCII keys/values, integer numbers and no duplicate keys in these fixtures.
    return sha256(json.dumps(service, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def personal(**legacy):
    return dict(mode="LIVE", account_schema="myrmeon-account/2", domain=dict(account="fixture", venue="binance", product="SPOT"),
                venue=dict(credential_revision=1), capital={}, limits={}, balances=[],
                allocations=[dict(strategy="desk-tickets", amount="100")], inventory=[],
                execution_risk=dict(manual_operator="private-operator", account_watch=True),
                account_policy=dict(schema="personal-policy/1"),
                execution_authorizations=[], market_sources=[], **legacy)


class Launcher(unittest.TestCase):
    def setUp(self):
        scratch = TemporaryDirectory(dir=Path(__file__).resolve().parent)
        self.addCleanup(scratch.cleanup)
        self.lane = Path(scratch.name)
        self.source = self.lane / "service.json"

    def review(self, service, approved, *, grants=(), funding="desk-tickets", worker=None, inspect=False):
        raw = json.dumps(service, indent=3).encode() + b"\r\n"
        self.source.write_bytes(raw)
        self.calls = []

        def native(binary, *action, request=None):
            self.assertEqual(binary, "myrmeon-control")
            if action[0] == "inspect-live-worker":
                self.assertIsNotNone(worker)
                return worker
            observed = cli.document(Path(request["service_config"]))
            self.assertEqual(observed, service)
            if action == ("credentials", "inspect-live"):
                return dict(lane_sha256=digest(observed), strategy_grants=list(grants),
                            manual_operator=observed["execution_risk"].get("manual_operator"),
                            required_components=["journal", "service", "reader"] + (["worker"] if grants else []),
                            funding_source=funding)
            self.assertEqual(action, ("credentials", "authorize-live"))
            self.calls.append(request)
            return {"approved_lane_sha256": digest(observed)}

        names = ["journal", "service", "reader"] + (["worker"] if grants else [])
        components = {n: dict(config=str(self.lane / (n + ".json")),
                              program=str(cli.binary(cli.NATIVE_BINS[n]))) for n in names}
        supervisor = dict(components=components, work_dir=str(self.lane),
                          report_path=str(self.lane / "supervisor-report.json"))
        (self.lane / "supervisor.json").write_text(json.dumps(supervisor), encoding="utf-8")
        args = SimpleNamespace(lane=self.lane, command="live-inspect" if inspect else "live-authorize",
                               reviewed_sha256=approved, initial_or_same=True)
        try:
            with patch.object(cli, "native", native):
                return cli.lane_command(args)
        finally:
            self.assertEqual(self.source.read_bytes(), raw)

    def test_retired_operator_cannot_be_reviewed_or_authorized(self):
        for venue, product in (("binance", "SPOT"), ("polymarket", "PREDICTION_CLAIM")):
            for extra in ({}, {"capital_management": False}):
                service = personal(**extra)
                service["domain"].update(venue=venue, product=product)
                service["execution_risk"]["manual_operator"] = "personal-order-v1"
                for inspect in (True, False):
                    with self.subTest(venue=venue, extra=extra, inspect=inspect), self.assertRaisesRegex(ValueError, "REINITIALIZE_REQUIRED"):
                        self.review(service, digest(service), inspect=inspect)
                    self.assertEqual(self.calls, [])

    def test_no_funding_yet_still_requires_current_opening(self):
        for version in (None, "myrmeon-account/1"):
            service = personal()
            if version is None:
                del service["account_schema"]
            else:
                service["account_schema"] = version
            for inspect in (True, False):
                with self.assertRaisesRegex(ValueError, "REINITIALIZE_REQUIRED"):
                    self.review(service, digest(service), inspect=inspect)
                self.assertEqual(self.calls, [])

    def test_original_and_copy(self):
        old = personal(capital_management=False)
        new = personal()
        pool = dict(personal(capital_management=True), allocations=[], execution_risk={})
        for service in (pool, old, personal(capital_management=None), personal(capital_management="false")):
            for inspect in (True, False):
                with self.assertRaisesRegex(ValueError, "REINITIALIZE_REQUIRED"):
                    self.review(service, digest(service), inspect=inspect)
                self.assertEqual(self.calls, [])
        summary = self.review(new, digest(new), inspect=True)
        self.assertEqual(summary["lane"]["lane_sha256"], digest(new))
        self.assertEqual(summary["lane"]["funding_source"], "desk-tickets")
        self.assertEqual(self.calls, [])
        result = self.review(new, digest(new))
        self.assertEqual(result["approved_lane_sha256"], digest(new))
        self.assertEqual(len(self.calls), 1)
        self.assertTrue(self.calls[0]["initial_or_same"])
        self.assertNotIn("replace_unused", self.calls[0])
        for source in (old, dict(new, venue=dict(credential_revision=2))):
            with self.assertRaisesRegex(ValueError, "changed between inspection"):
                self.review(new, digest(source))
            self.assertEqual(self.calls, [])

    def test_worker_and_grant(self):
        identity = dict(strategy_id="A", strategy_version="1", manifest_digest="a"*64, program_digest="b"*64)
        grant = dict(identity, max_order_deadline_ns=20)
        worker = dict(identity, order_deadline_ns=20, source_bindings=[])
        service = dict(personal(), execution_risk={}, execution_authorizations=[grant],
                       allocations=[dict(strategy="A", amount="100")])
        (self.lane / "worker.json").write_text(json.dumps(worker), encoding="utf-8")
        obsolete = dict(service, capital_management=False)
        for inspect in (True, False):
            with self.assertRaisesRegex(ValueError, "REINITIALIZE_REQUIRED"):
                self.review(obsolete, digest(obsolete), grants=[grant], worker=worker, funding=None, inspect=inspect)
            self.assertEqual(self.calls, [])
        summary = self.review(service, digest(service), grants=[grant], worker=worker, funding=None, inspect=True)
        self.assertEqual(summary["worker"], worker)
        self.assertEqual(self.calls, [])
        self.review(service, digest(service), grants=[grant], worker=worker, funding=None)
        self.assertEqual(len(self.calls), 1)
        for changed in (dict(worker, strategy_id="B"), dict(worker, order_deadline_ns=21)):
            with self.assertRaises(ValueError):
                self.review(service, digest(service), grants=[grant], worker=changed, funding=None)
            self.assertEqual(self.calls, [])
        with self.assertRaises(ValueError):
            self.review(personal(), digest(personal()))
        self.assertEqual(self.calls, [])

    def test_paper_delegation(self):
        paper = dict(personal(), mode="PAPER", order_deadline_ns=20)
        for name in ("control.json", "venue.json"):
            (self.lane / name).write_bytes(b"{}")
        self.source.write_bytes(json.dumps(paper).encode())
        cli.write(self.lane / "paper-delegation.json", cli.delegation_binding(self.lane, 1, 100))
        self.assertEqual(cli.delegated_expiry(self.lane, paper, 1, 20, 99), 100)
        for args in ((paper, 2, 20, 99), (paper, 1, 20, 100), (paper, 1, 21, 99),
                     (personal(), 1, 20, 99)):
            with self.assertRaises(ValueError):
                cli.delegated_expiry(self.lane, *args)
        paper["order_deadline_ns"] = 21
        self.source.write_bytes(json.dumps(paper).encode())
        with self.assertRaises(ValueError):
            cli.delegated_expiry(self.lane, paper, 1, 20, 99)


@dataclass(frozen=True)
class Binding:
    alias: str
    environment: str
    venue: str
    verified_wallet: str
    product: str
    owner: str
    journal: str
    approved_digest: str
    revision: int
    generation: int

    def wallet(self):
        return self.environment, self.venue, self.verified_wallet, self.product


def original_owner(candidate, records):
    """Compare preverified records for one wallet, never infer identity from an alias."""
    if (not all(candidate.wallet()) or not candidate.owner or not candidate.journal
            or len(candidate.approved_digest) != 64 or candidate.revision <= 0 or candidate.generation <= 0):
        raise ValueError("Incomplete binding")
    matches = [r for r in records if r.wallet() == candidate.wallet()]
    if not matches or any(replace(r, alias=candidate.alias) != candidate for r in matches):
        raise ValueError("Missing, conflicting or stale owner")
    return matches[0].owner


class EvidenceReview(unittest.TestCase):
    def test_alias(self):
        old = Binding("first", "LIVE", "binance", "wallet-1", "SPOT", "A", "log-1",
                      digest(personal(capital_management=False)), 1, 7)
        alias = replace(old, alias="second")
        self.assertEqual(original_owner(alias, [old, alias]), "A")
        for change in (dict(owner="B"), dict(journal="log-2"), dict(revision=2),
                       dict(generation=8), dict(approved_digest=digest(personal()))):
            conflict = replace(alias, **change)
            with self.assertRaises(ValueError):
                original_owner(alias, [old, conflict])
        for change in (dict(verified_wallet=""), dict(environment="PAPER"), dict(product="USD-M")):
            with self.assertRaises(ValueError):
                original_owner(replace(alias, **change), [old])


if __name__ == "__main__":
    unittest.main(verbosity=2)
