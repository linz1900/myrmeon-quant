"""B08 synthetic migration checks. Run python -B tests/migration_preflight.py.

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
    return dict(mode="LIVE", domain=dict(account="fixture", venue="binance", product="SPOT"),
                venue=dict(credential_revision=1), capital={}, limits={}, balances=[],
                allocations=[dict(strategy="desk-tickets", amount="100")], inventory=[],
                execution_risk=dict(manual_operator="personal-order-v1", account_watch=True),
                execution_authorizations=[], market_sources=[], **legacy)


def check_empty_baseline(service):
    """Restricted to the synthetic empty-grant SPOT fixtures below."""
    legacy = service.get("capital_management", False)
    if type(legacy) is not bool or service["execution_authorizations"] != []:
        raise ValueError("Unexpected baseline")
    if legacy:
        if service["allocations"] or service["inventory"] or service["execution_risk"].get("manual_operator"):
            raise ValueError("Dedicated pool mixed with existing ownership")
        return "UNALLOCATED"
    risk = service["execution_risk"]
    if (risk.get("manual_operator") != "personal-order-v1" or risk.get("account_watch") is not True
            or [row["strategy"] for row in service["allocations"]] != ["desk-tickets"]):
        raise ValueError("Incomplete personal binding")
    return "desk-tickets"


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

    def test_original_and_copy(self):
        old = personal(capital_management=False)
        new = personal()
        pool = dict(personal(capital_management=True), allocations=[], execution_risk={})
        for service, funding in ((old, "desk-tickets"), (new, "desk-tickets"), (pool, "UNALLOCATED")):
            with self.subTest(funding=funding, approved=digest(service)):
                summary = self.review(service, digest(service), funding=funding, inspect=True)
                self.assertEqual(summary["lane"]["lane_sha256"], digest(service))
                self.assertEqual(summary["lane"]["funding_source"], funding)
                self.assertEqual(self.calls, [])
                if "capital_management" in service:
                    with self.assertRaisesRegex(ValueError, "has been removed"):
                        self.review(service, digest(service), funding=funding)
                    self.assertEqual(self.calls, [])
                    continue
                result = self.review(service, digest(service), funding=funding)
                self.assertEqual(result["approved_lane_sha256"], digest(service))
                self.assertEqual(len(self.calls), 1)
                self.assertTrue(self.calls[0]["initial_or_same"])
        for source, copy in ((old, new), (new, old), (old, dict(old, venue=dict(credential_revision=2)))):
            with self.assertRaises(ValueError):
                self.review(copy, digest(source))
            self.assertEqual(self.calls, [])

    def test_worker_and_grant(self):
        identity = dict(strategy_id="A", strategy_version="1", manifest_digest="a"*64, program_digest="b"*64)
        grant = dict(identity, max_order_deadline_ns=20)
        worker = dict(identity, order_deadline_ns=20, source_bindings=[])
        service = dict(personal(), execution_risk={}, execution_authorizations=[grant],
                       allocations=[dict(strategy="A", amount="100")])
        (self.lane / "worker.json").write_text(json.dumps(worker), encoding="utf-8")
        for static in (service, dict(service, capital_management=False)):
            summary = self.review(static, digest(static), grants=[grant], worker=worker, funding=None, inspect=True)
            self.assertEqual(summary["worker"], worker)
            self.assertEqual(self.calls, [])
            if "capital_management" in static:
                with self.assertRaisesRegex(ValueError, "has been removed"):
                    self.review(static, digest(static), grants=[grant], worker=worker, funding=None)
                self.assertEqual(self.calls, [])
            else:
                self.review(static, digest(static), grants=[grant], worker=worker, funding=None)
                self.assertEqual(len(self.calls), 1)
        for changed in (dict(worker, strategy_id="B"), dict(worker, order_deadline_ns=21)):
            with self.assertRaises(ValueError):
                self.review(service, digest(service), grants=[grant], worker=changed, funding=None)
            self.assertEqual(self.calls, [])
        with self.assertRaises(ValueError):
            self.review(personal(), digest(personal()))
        self.assertEqual(self.calls, [])

    def test_paper_delegation(self):
        paper = dict(personal(capital_management=False), mode="PAPER", order_deadline_ns=20)
        for name in ("control.json", "venue.json"):
            (self.lane / name).write_bytes(b"{}")
        self.source.write_bytes(json.dumps(paper).encode())
        cli.write(self.lane / "paper-delegation.json", cli.delegation_binding(self.lane, 1, 100))
        self.assertEqual(cli.delegated_expiry(self.lane, paper, 1, 20, 99), 100)
        for args in ((paper, 2, 20, 99), (paper, 1, 20, 100), (paper, 1, 21, 99),
                     (personal(), 1, 20, 99)):
            with self.assertRaises(ValueError):
                cli.delegated_expiry(self.lane, *args)
        del paper["capital_management"]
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


def rollback(before, current, readable_versions, readbacks, *, writer_exited):
    """Evidence only. A compatible reader must preserve even post-upgrade facts."""
    if writer_exited is not True or not before or current[:len(before)] != before:
        return False
    if any(version not in readable_versions for version, _ in current):
        return False
    return len(readbacks) == 2 and all(replayed == current for replayed in readbacks)


class EvidenceReview(unittest.TestCase):
    def test_empty_grant_matrix(self):
        for service in (personal(), personal(capital_management=False)):
            self.assertEqual(check_empty_baseline(service), "desk-tickets")
        pool = dict(personal(capital_management=True), allocations=[], execution_risk={})
        self.assertEqual(check_empty_baseline(pool), "UNALLOCATED")
        for service in (personal(capital_management=True), dict(personal(), execution_risk={}),
                        dict(personal(), allocations=[]), dict(pool, inventory=[{"asset": "ETH"}]),
                        dict(pool, execution_authorizations=[{"strategy_id": "A"}]),
                        *(personal(capital_management=bad) for bad in (None, "false", 0, 1, [], {}))):
            with self.subTest(service=service), self.assertRaises(ValueError):
                check_empty_baseline(service)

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

    def test_rollback(self):
        old = ((1, "allocated-100"),)
        tail = old + ((1, "fee-1"),)
        upgraded = tail + ((2, "returned-25"),)
        for current, versions, reads, exited, expected in (
            (tail, {1}, [tail, tail], True, True),
            (tail, {1}, [tail, tail], False, False),
            (tail, {1}, [tail], True, False),
            (tail, {1}, [tail, old], True, False),
            (upgraded, {1}, [upgraded, upgraded], True, False),
            (upgraded, {1, 2}, [old, old], True, False),
            (upgraded, {1, 2}, [upgraded, upgraded], True, True),
        ):
            with self.subTest(current=current, versions=versions, reads=reads, exited=exited):
                self.assertEqual(rollback(old, current, versions, reads, writer_exited=exited), expected)


if __name__ == "__main__":
    unittest.main(verbosity=2)
