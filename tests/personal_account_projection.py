"""Synthetic account projection and activity checks; no real profile or orders."""
import hashlib
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

here = Path(__file__).resolve().parent
sys.path[:0] = [str(here.parent / p) for p in ("mcp", "desktop/bridge", "release/runtime")]
import Myrmeon as runtime
from operator_live import PersonalOperator


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value), encoding="utf-8")


def fingerprint(lane, value):
    return hashlib.sha256(json.dumps([str(lane), value], sort_keys=True).encode()).hexdigest()


with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp).resolve()
    config = home / "config"
    root = config / "personal"
    program = home / "program"
    program.mkdir()
    lane = root / "live/owner-fixture/0123456789abcdef01234567"
    lane.mkdir(parents=True)
    account = dict(account_id="fixture", venue="binance", product="SPOT", environment="LIVE",
                   state="CONFIGURED", revision=3, live_enabled=True)
    for name in ("service", "control", "reader", "journal", "supervisor"):
        save(lane / (name + ".json"), {"fixture": name})
    common = dict(mode="LIVE", token="fixture", control_token="fixture-local", timeline="fixture",
                  boot_file=str(lane / "boot"))
    save(lane / "control.json", dict(common, scope="binance-BTCUSDT", principal="private-operator",
                                       control_addr="127.0.0.1:1234"))
    save(lane / "service.json", {
        **common, "bind": "127.0.0.1:1234", "account_schema": "myrmeon-account/2", "execution_authorizations": [],
        "domain": {"venue": "binance", "product": "SPOT", "account": "fixture", "instrument": "BTCUSDT", "risk_domain": "fixture-risk"},
        "venue": {"credential_revision": 3}, "base": "BTC", "quote": "USDT", "fee_bps": 10,
        "capital": {"cap": "100"}, "limits": {"max_order_notional": "20", "max_in_flight_notional": "40",
            "max_position_notional": "80", "min_order_notional": "1", "max_open_orders": 2, "price_band_bps": 250},
        "account_policy": {"schema":"personal-policy/1", "sources": {
            "max_order_notional": "EXPLICIT", "price_band_bps": "EXPLICIT", "max_open_orders": "DEFAULT"}},
        "execution_risk": {"manual_operator": "private-operator"},
    })
    save(lane / "live-review.json", {"lane": {"lane_sha256": "a" * 64}})
    contracts = root / "manual-contracts"
    intent = {"kind": "SINGLE_EXECUTION", "execution_id": "activation-request"}
    pin = ["personal-account/1", "a" * 64, True, intent]
    digest = fingerprint(lane, pin)
    save(contracts / ("1" * 32 + ".json"), intent)
    save(contracts / ("1" * 32 + ".review.json"), {"strategy": "personal-account",
        "lane": lane.relative_to(root).as_posix(), "review": digest})
    save(contracts / ("1" * 32 + ".submitted.json"), {"review_sha256": digest})
    status = {"mode": "LIVE", "scope": "binance-BTCUSDT", "account_id": "fixture", "risk_domain": "fixture-risk",
              "writer_instance_id": "writer", "boot_namespace": "boot", "writer_epoch": 4,
              "type": "STATUS_REPORT", "economic_restore_complete": True, "stopped": False, "gateway_stopped": False,
              "send_control": "AUTHORIZED", "restore_reason": "DURABLE_REPLAY_AND_VENUE_RECONCILIATION_COMPLETE",
              "responsibilities": {"as_of_ns": 123, "journal_durable": 7, "risk": {
                  "account_runtime": {"sync_ready": True},
                  "account_watch": {"last_match_ns": 100, "trusted": True}}}}

    unopened = dict(account, live_enabled=False)
    approved = runtime._desk_digest(runtime.document(lane/"service.json"))
    account = {**account, "service_config": str(lane / "service.json"),
                   "approved_lane_sha256": approved, "registered_lane_sha256": approved,
                   "registered_revision": account["revision"], "registered_risk_domain": "fixture-risk"}

    class CLI:
        document = staticmethod(runtime.document)
        _desk_digest = staticmethod(runtime._desk_digest)
        personal_fingerprint = staticmethod(fingerprint)
        def __init__(self): self.current = status; self.account = account
        manual_authority = staticmethod(runtime.manual_authority)
        account_limit_evidence = staticmethod(runtime.account_limit_evidence)
        trading_permission = staticmethod(runtime.trading_permission)
        registered_lane = staticmethod(runtime.registered_lane)
        local_database_issue = staticmethod(runtime.local_database_issue)
        def _recovery_evidence(self, _lane, _epoch=None, _writer_instance_id=None):
            return ["VENUE_TAPE"], ["SPOT_OPEN_SET_MISMATCH"]
        def native(self, name, *args, **kwargs):
            if args[:2] == ("credentials", "status"): return {"accounts": [self.account]}
            if args[-1] == "status":
                if self.current is None: raise ValueError("offline")
                if self.current == "timeout": raise subprocess.TimeoutExpired("fixture", 3)
                return self.current
            raise AssertionError((name, args))

    cli = CLI()
    op = PersonalOperator(config, program)
    op.cli = lambda: cli
    row = op.accounts()["accounts"][0]
    assert row["service_status"] == "available" and row["allowed_actions"] == []
    assert row["last_sync_at_ns"] == 100
    for risk in ({}, {"account_runtime": {"sync_ready": False, "sync_reason": "FIRST_SYNC_PENDING"}},
                 {"account_runtime": {"sync_ready": True}, "account_watch": {"trusted": False}},
                 {"account_runtime": {"sync_ready": True}, "conflict": True}):
        cli.current = {**status, "responsibilities": {"as_of_ns": 456, "risk": risk}}
        pending = op.accounts()["accounts"][0]
        assert pending["service_status"] == "sync_unverified" and pending["allowed_actions"] == []
        assert pending["last_sync_at_ns"] is None
    cli.current = status
    assert row["ticket_defaults"]["max_order"] == "20"
    assert row["ticket_defaults"]["max_open_orders"] == 2
    assert row["ticket_defaults"]["limit_evidence"]["max_open_orders"] == dict(
        state="FINITE", source="DEFAULT", value=2)
    assert row["ticket_defaults"]["price_band_bps"] == 250
    service = runtime.document(lane / "service.json")
    for value in (0, 2**53 + 1, 2**63 - 1):
        adjusted = {**service, "limits": dict(service["limits"], max_open_orders=value)}
        save(lane / "service.json", adjusted)
        digest = runtime._desk_digest(adjusted)
        cli.account = dict(account, approved_lane_sha256=digest, registered_lane_sha256=digest)
        rendered = json.loads(json.dumps(op.accounts()))["accounts"][0]["ticket_defaults"]
        assert rendered["max_open_orders"] == (str(value) if value > 2**53 - 1 else value)
        assert rendered["limit_evidence"]["max_open_orders"]["state"] == "FINITE"
    save(lane / "service.json", service)
    cli.account = account
    assert "recovery_receipt" not in row
    cli.current = None
    row = op.accounts()["accounts"][0]
    assert row["service_status"] == "control_unavailable" and row["allowed_actions"] == ["retry"]
    assert "recovery_receipt" not in row
    cli.current = "timeout"
    row = op.accounts()["accounts"][0]
    assert row["service_status"] == "control_unavailable" and row["allowed_actions"] == ["retry"]
    assert row["detail"] == "CONTROL_QUERY_TIMEOUT" and "recovery_receipt" not in row
    cli.current = {**status, "stopped": True, "gateway_stopped": True, "send_control": "PARENT_STOP",
                   "stop_reason": "maintenance-upgrade-test"}
    row = op.accounts()["accounts"][0]
    assert row["service_status"] == "maintenance_stopped" and row["allowed_actions"] == ["resume"]
    assert "recovery_receipt" not in row
    cli.current = {**status, "stopped": True, "gateway_stopped": True, "send_control": "PARENT_STOP",
                   "stop_reason": "user-emergency"}
    row = op.accounts()["accounts"][0]
    assert row["service_status"] == "emergency_stopped" and row["allowed_actions"] == []
    assert "recovery_receipt" not in row
    cli.current = {**status, "economic_restore_complete": False, "restore_reason": "VENUE_TAPE_NOT_CONFIGURED"}
    row = op.accounts()["accounts"][0]
    assert row["service_status"] == "needs_review" and row["allowed_actions"] == []
    assert row["missing_evidence"] == ["VENUE_TAPE"]
    assert row["recovery_conflicts"] == ["SPOT_OPEN_SET_MISMATCH"]
    cli.account = {**account, "service_config": None}
    assert op.accounts()["accounts"][0]["service_status"] == "needs_repair"
    cli.account = unopened
    assert op.accounts()["accounts"][0]["service_status"] == "not_enabled"
    cli.account = account

    cli.current = status
    calls=[]
    def personal_control(lane_arg, operation, request_id, **fields):
        assert lane_arg == lane and operation == "ACCOUNT_ACTIVITY"
        calls.append({"request_id": request_id, **fields})
        return {"status": "OK", "request_id": request_id, "revision": 7,
            "scope": {"account": "fixture"}, "observed_at_ns": 123, "next_cursor": None,
            "complete": True, "reason": None, "unverified": [],
            "requests": [{"request_id": "order-request", "state": "ACKED", "reason": None,
                "write": "CONFIRMED", "liability": "RESERVED", "available_actions": ["CANCEL"],
                "order_id": "o" * 64}],
            "orders": [{"id": "o" * 64, "_request_id": "order-request", "state": "ACKED",
                "cancelable": True, "revision": "r" * 64}]}
    cli.personal_control = personal_control
    activity = op.activity("fixture")
    assert activity["complete"] is True and activity["requests"][0]["request_id"] == "order-request", activity
    assert activity["orders"][0]["_request_id"] == "order-request"
    assert activity["revision"] == "7" and activity["scope"] == {"account": "fixture", "lane_id": lane.name}
    assert calls[0]["account_id"] == "fixture" and calls[0]["limit"] == 25
    assert "cursor" not in calls[0]
    op.activity("fixture", "7:25", 10)
    assert calls[1]["cursor"] == "7:25" and calls[1]["limit"] == 10

    def changed_control(*args, **fields):
        result = personal_control(*args, **fields)
        return {**result, "revision": 8, "reason": "REVISION_CHANGED", "complete": False,
                "requests": [], "orders": []}
    cli.personal_control = changed_control
    changed = op.activity("fixture", "7:25", 10)
    assert len(calls) == 3 and calls[-1]["cursor"] == "7:25"
    assert changed["reason"] == "REVISION_CHANGED" and changed["revision"] == "8"
    assert not changed["complete"] and not changed["orders"] and not changed["requests"]

    cli.personal_control = lambda *args, **fields: {
        **personal_control(*args, **fields), "scope": {"account": "other"}}
    invalid = op.activity("fixture")
    assert invalid["reason"] == "ACTIVITY_REPLY_INVALID"
    assert not invalid["complete"] and not invalid["orders"] and not invalid["requests"]

    def cancel_control(lane_arg, operation, request_id, **fields):
        assert lane_arg == lane and operation == "CANCEL" and request_id == "order-request"
        return {"status": "OK", "request_id": request_id, **fields}
    cli.personal_control = cancel_control
    op.account_order_action({"account": "fixture", "request_id": "order-request", "operation": "CANCEL",
                             "order": "a" * 64, "order_revision": "b" * 64})

print("PASS current-account projection, explicit stop distinctions, ticket policy, native activity page, account order action")
