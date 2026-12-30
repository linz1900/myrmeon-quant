"""Exercise actual controlled capital control, ledger, Journal and private operator on loopback."""
import argparse
import os
import subprocess
from contextlib import nullcontext
from unittest.mock import patch
from pathlib import Path
import tempfile
import time
import uuid

from check_desk_parallel import (ConflictingTradePeer, DualGapPeer, EqualBidPeer,
                                 JointSettlementPeer, LostManualReceiptPeer, LostReceiptPeer,
                                 OutsidePeer, ParallelPeer, ReceiptPeer)
from check_owner_reuse import Peer
from check_personal_contract import FixtureProcess
from check_personal_resume import cold_recovery
from check_supervised_execution import EXE, cli, database, read, save, supervised, write_feed
from check_supervised_retirement import Retirement, wait_for


LATE_ALLOCATION = ("parallel-receipt-principal", "parallel-receipt-manual", "parallel-receipt-manual-cut",
                   "parallel-receipt-revoke")
PARALLEL_PEERS = {
    "parallel-gtc": ParallelPeer,
    "parallel-dual": DualGapPeer,
    "parallel-equal": EqualBidPeer,
    "parallel-receipts": ReceiptPeer,
    "parallel-receipt-cut": LostReceiptPeer,
    "parallel-receipt-principal": ReceiptPeer,
    "parallel-receipt-manual": ReceiptPeer,
    "parallel-receipt-manual-cut": LostManualReceiptPeer,
    "parallel-receipt-revoke": ReceiptPeer,
    "parallel-external": OutsidePeer,
    "parallel-joint": JointSettlementPeer,
    "parallel-conflict": ConflictingTradePeer,
}


def external_worker(out, bins, grant_id, expiry, source, binding):
    import sys
    from hashlib import sha256
    from types import SimpleNamespace
    from check_strategy_paper import ROOT
    with patch.object(sys, "path", [str(ROOT / "desktop/bridge"), str(ROOT / "mcp"), *sys.path]):
        from operator_live import PersonalOperator
        from myrmeon_mcp_product import inventory_composition
    language = "PYTHON" if source.suffix == ".py" else "RUST_PROCESS"
    digest = sha256(source.read_bytes()).hexdigest()
    spec = inventory_composition(dict(inventory_target=dict(
        strategy_id="A", strategy_version="v1", language=language, source_sha256=digest,
        source_binding=binding, native_ioc=True, order_deadline_ns=2_000_000_000,
        entry="107", exit="109", size="0.05")))
    with patch.dict(cli["native"].__globals__, binary=lambda name: bins / (name + EXE)):
        result = cli["native"]("myrmeon-replay", "--research", request=dict(spec, action="compose"))
        assert result["ok"], result.get("validation")
        request = result["request"]
        payload = dict(strategy_request=request, command_id="activate-a", grant_id=grant_id, grant_generation=1,
                       allocation_id="a", contract_id="flat-a", generation=1, kind="CONTINUOUS", expires_at_ms=expiry)
        command = cli["capital_contract"](payload, "LIVE_CONTROLLED", desk_limits={"max_order": "8"})
    profile = SimpleNamespace(root=out / "private", program=ROOT)
    folder = profile.root / "strategies"
    folder.mkdir(parents=True)
    (folder / (digest + source.suffix)).write_bytes(source.read_bytes())
    action = request["program"]["rules"][0]["action"]
    for _ in range(2):
        PersonalOperator.callback_profile(profile, action, lane=out)
    return dict(command, action="ACTIVATE_CONTRACT")


def activation_command(out, bins, grant_id, expiry, worker_file=None, *, strategy="A", grant_generation=1):
    # Compose a real native strategy whose entry condition stays false on the
    # synthetic feed. Use the controlled Reader's existing primary route.
    from check_strategy_paper import fixture
    scope, binding, *_ = fixture(None, "SPOT", None)
    scope["venue"] = "binance"
    assert scope == dict(venue="binance", product="SPOT", instrument="BTCUSDT")
    if worker_file:
        return external_worker(out, bins, grant_id, expiry, worker_file, binding)
    return native_activation(bins, grant_id, expiry, strategy, grant_generation, scope, binding,
                             Retirement("flat").rules("SPOT")[:1], "flat-" + strategy.lower())


def native_activation(bins, grant_id, expiry, strategy, grant_generation, scope, binding, rules, contract_id):
    spec = cli["compose"](strategy, scope, binding, rules)
    with patch.dict(cli["native"].__globals__, binary=lambda name: bins / (name + EXE)):
        composed = cli["native"]("myrmeon-replay", "--research", request=dict(spec, action="compose"))
    assert composed["ok"], composed.get("validation")
    request = composed["request"]
    digests = {d["name"]: d["sha256"] for d in composed["validation"]["digests"]["values"]}
    definition = dict(instrument=scope["instrument"], manifest=request["manifest"], program=request["program"],
                      desk_limits_v2=dict(max_order="8"))
    contract = dict(strategy_id=strategy, allocation_id=strategy.lower(), contract_id=contract_id, generation=1,
                    kind="CONTINUOUS", execution_id=None, expires_at_ms=expiry, definition=definition,
                    manifest_digest=digests["manifest"], program_digest=digests["program"],
                    config_digest=cli["_desk_digest"](definition))
    return dict(action="ACTIVATE_CONTRACT", command_id="activate-" + strategy.lower(), grant_id=grant_id,
                grant_generation=grant_generation, contract=contract)


def exercise(out, peer, proc, control, bins, scenario, db, split_risk=None, worker_file=None, boundary=None, switches=None,
             concurrent_manual=False, manual_fill=False, manual_restarts=False, transfer_observer=None, transfer_depth=None):
    svc = read(out / "service.json")
    assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["addr"].startswith("127.0.0.1:")
    assert svc["venue"]["adapter"] == "BINANCE_NATIVE_LOOPBACK"
    assert svc["allocations"] == [dict(strategy="desk-tickets", asset="USDT", amount="10000")]
    assert not svc["execution_authorizations"] and not peer.submitted
    if split_risk:
        from check_desk_split import account_evidence
        verify_risk = account_evidence(svc, split_risk)
    domain = svc["domain"]
    private = "private-operator"
    member = dict(service_config=str(out / "service.json"), control_config=str(out / "control.json"),
                  principal=private, account_id=domain["account"], credential_revision=svc["venue"]["credential_revision"],
                  product=domain["product"], venue=domain["venue"], instrument=domain["instrument"], asset=svc["quote"])

    def call(request, principal=private):
        path = out / "probe.json"
        save(path, request)
        return control("--config", member["control_config"], "--action", "capital",
                       "--principal", principal, "--request", str(path), "--command-id", uuid.uuid4().hex)

    def status():
        return call(dict(action="STATUS"))

    def grant_call(request, **extra):
        bundle = dict(batch_id=request["grant_id"], asset_limits={"USDT": request["principal_limit"]},
                      lanes=[dict(member, request=request)], **extra)
        return control("capital", "grant", data=bundle)

    def exit_call(request, **overrides):
        data = dict(member, request=request)
        data.update(overrides)
        return control("capital", "exit-principal", data=data)

    def must_reject(operation, *args, **kwargs):
        try:
            operation(*args, **kwargs)
        except subprocess.CalledProcessError:
            return
        raise AssertionError("unexpected approval of an unproven capital command")

    def approve(plan):
        result = grant_call(plan["request"])
        assert result["status"] == "OK", result
        return result["members"][0]["reply"]["receipt"]

    def lose_reply(submit, payload):
        # Let the real control process finish, but discard its output before
        # the caller can parse or save a receipt. Only STATUS may resolve it.
        def drop_output(args, **kwargs):
            subprocess.run(args, stdout=subprocess.DEVNULL, check=True, **kwargs)
            raise subprocess.TimeoutExpired(args, kwargs["timeout"])

        with patch.object(subprocess, "check_output", drop_output):
            try:
                submit(payload)
            except subprocess.TimeoutExpired:
                pass
            else:
                raise AssertionError("caller unexpectedly received a reply")

    def recover_lost_reply(submit, payload, command):
        lose_reply(submit, payload)
        result = call(dict(action="STATUS", grant_id=grant_id, grant_generation=1,
                           desktop_commands=[command]))
        assert result["status"] == "OK" and not result["workers"] and not result["current_contracts"]
        receipt, = result["receipts"]
        assert receipt["status"] == "DURABLE" and receipt["receipt"]["command_id"] == command["command_id"]
        return receipt

    def state(*, allow_pending_expiry=False):
        row = status()
        assert row["status"] == "OK" and not row["workers"], row.get("status")
        capital = row["capital"]
        assert not capital["contracts"]
        if allow_pending_expiry and capital["projection"] == "AWAITING_JOURNAL":
            assert capital["grant_expired"] and not capital["source_balance"]["funding_evidence_ready"]
            return None
        assert capital["projection"] == "DURABLE", capital["projection"]
        return capital

    def inactive():
        return wait_for(state, lambda item: item["source_balance"]["exit_evidence_ready"], seconds=16)

    off = {"mode": "OFF"}
    total_off, deadline_off = switches if scenario == "parallel-equal" and switches else (False, False)

    def check(used):
        # A new durable event can invalidate the last matching observation.
        # Wait on a read, never on repeated attempts to move money.
        row = wait_for(state, lambda item: item["source_balance"]["funding_evidence_ready"], seconds=16)
        source = row["source_balance"]
        assert source["book"] == "desk-tickets" and source["asset"] == "USDT"
        assert source["free"] == str(10000 - used) and source["reserved"] == "0", source
        assert row["allocated_principal"] == str(used)
        assert row["remaining_principal"] == (off if total_off else str(3000 - used))
        assert row["task_remaining"] == {"trend": str(2000 - used)}
        assert sum(int(b["free_cash"]) for b in row["allocations"]) == used
        assert not peer.submitted
        if split_risk:
            verify_risk(call)
        return row

    if scenario == "settlement-cut":
        from check_desk_mixed_grants import exercise_mixed
        return exercise_mixed(out, peer, control, db, svc, call, status, approve, *switches,
                              manual_fill=True, settlement=(proc, bins))

    if scenario == "grant-mixed":
        from check_desk_mixed_grants import exercise_mixed
        return exercise_mixed(out, peer, control, db, svc, call, status, approve, *switches,
                              manual_fill=manual_fill, restarts=(proc, bins) if manual_restarts else None)

    if scenario == "grant-switches":
        from check_desk_switches import exercise_switches
        return exercise_switches(out, peer, proc, control, bins, db, svc, call, status, *switches)

    if scenario == "auto-renew":
        from check_desk_renewal import exercise_renewal
        return exercise_renewal(out, peer, control, db, svc, member, call, status, approve, must_reject, boundary)

    if scenario == "task-addition":
        from check_desk_task_addition import exercise_task_addition
        return exercise_task_addition(out, peer, proc, control, bins, db, svc, call, status, approve, lose_reply)

    grant_id = "desk-test"
    can_add = scenario != "late-renewal"
    strategies = ["A", "B", "C"] if scenario in {"split", *LATE_ALLOCATION} else ["A", "B"]
    if scenario == "parallel-receipt-revoke":
        strategies.append("D")  # An unused destination for a reviewed post-revocation refusal.
    now = time.time_ns() // 1_000_000
    expiry = now + (60000 if scenario in {"expiry", "extension-cut"} else 600_000)
    if deadline_off:
        expiry = off
    limit = off if total_off else "3000"
    if scenario == "parallel-equal":
        print("Equal bids", "total_off", total_off, "deadline_off", deadline_off, flush=True)
    first = cli["desk_authorization_plan"](svc, status(), command_id="first-grant",
        expires_at_ms=expiry, now_ms=now, terms=dict(grant_id=grant_id, principal_limit=limit,
            instruments=["BTCUSDT"], tasks=dict(trend=dict(
                max_principal="2000", allow_rotation=True, allow_additional_principal=can_add, strategies=strategies))))
    request = first["request"]
    scope = request["principal_source"]
    for wrong in (dict(request, principal_source=dict(scope, account="different-account")),
                  dict(request, principal_source=dict(scope, settlement_asset="BUSD")),
                  dict(request, task_limits=dict(trend=dict(request["task_limits"]["trend"],
                                                           max_principal="10001" if total_off else "3001"))),
                  {k: v for k, v in request.items() if k != "principal_source"}):
        try:
            grant_call(wrong)
        except subprocess.CalledProcessError:
            assert status()["status"] == "UNBOUND"
        else:
            raise AssertionError("wrong source was accepted")
    if scenario == "lifecycle":
        grant_receipt = recover_lost_reply(grant_call, request, request)["receipt"]
    else:
        grant_receipt = approve(first)
    assert grant_receipt == approve(first)
    empty = check(0)
    assert empty["grant"]["principal_limit"] == limit and empty["grant"]["expires_at_ms"] == expiry
    assert empty["grant"]["credential_binding"] == first["service_sha256"]
    assert empty["grant"]["task_limits"]["trend"]["allow_additional_principal"] is can_add
    assert "max_reinvest_bps" not in empty["grant"]
    print("PASS native approval and exact duplicate, no cash moved", flush=True)
    def plan(**details):
        snapshot = status()
        reviewed = cli["desk_principal_plan"](svc, snapshot, **details)
        assert reviewed["service_sha256"] == first["service_sha256"]
        assert reviewed["grant"] == empty["grant"]
        assert reviewed == cli["desk_principal_plan"](svc, snapshot, **details)
        return cli["desk_principal_confirmation"](reviewed, reviewed["review_sha256"])

    draw = plan(action="ALLOCATE", command_id="draw-a", allocation_id="a", strategy_id="A",
                amount="800", allow_additional_principal=can_add, task_id="trend")
    spare = dict(action="ALLOCATE", command_id="stale-b", allocation_id="b", strategy_id="B",
                 amount="100", allow_additional_principal=can_add, task_id="trend")
    stale = plan(**spare)
    assert call(draw["command"])["status"] == "BLOCKED"
    assert call(dict(draw, review_sha256="0"*64))["status"] == "BLOCKED"
    assert check(0) == empty
    posted = recover_lost_reply(call, draw, draw["command"]) if scenario == "lifecycle" else call(draw)
    assert posted["status"] == "DURABLE", posted
    assert call(draw) == posted
    funded = check(800)
    if scenario in {"order-overlap", "overlap-cut", *PARALLEL_PEERS}:
        if scenario in LATE_ALLOCATION:
            peer.late_plan = plan
            peer.late_manual = scenario != "parallel-receipt-principal"
            if scenario == "parallel-receipt-revoke":
                peer.revoke = lambda request: control("capital", "revoke", data=dict(member, request=request))
        from check_desk_order_overlap import exercise_overlap
        return exercise_overlap(out, peer, proc, control, bins, db, svc, call, status, check, plan, native_activation)

    if scenario == "sibling-exit":
        from check_desk_sibling_exit import exercise_sibling_exit
        return exercise_sibling_exit(out, peer, proc, control, bins, db, svc, call, status, check, plan,
                                     lose_reply, native_activation)

    if scenario == "revoked-exit":
        from check_desk_revoked_exit import exercise_revoked_exit
        return exercise_revoked_exit(out, peer, proc, control, bins, db, svc, call, status, check, plan, lose_reply)

    if scenario in {"transfer-revoke", "inventory-exit"}:
        from check_desk_transfer_revoke import exercise_transfer_revoke
        return exercise_transfer_revoke(
            out, peer, proc, control, bins, db, svc, call, status, check, funded, lose_reply, must_reject,
            observer=transfer_observer, transfer_depth=transfer_depth,
            exit_position=(lambda request: control("capital", "exit-position", data=dict(member, request=request)))
            if scenario == "inventory-exit" else None,
            revoke=lambda request: control("capital", "revoke", data=dict(member, request=request)))

    if scenario in {"takeover", "takeover-stale"}:
        from check_desk_takeover import exercise_takeover
        return exercise_takeover(out, peer, proc, control, bins, db, svc, call, status, check,
                                 funded, lose_reply, must_reject, stale_transfer=scenario == "takeover-stale")

    if scenario in {"extension-cut", "extension-proof"}:
        from check_desk_extension_cut import exercise_cut
        return exercise_cut(out, peer, proc, control, bins, db, svc, call, status, funded, boundary)

    if scenario == "extension-workers":
        from check_desk_extension_workers import exercise_workers
        return exercise_workers(out, peer, proc, control, bins, db, svc, call, status, check,
                                plan, approve, activation_command, lose_reply, concurrent_manual=concurrent_manual)

    if scenario == "extension":
        from check_desk_extension import exercise_extension
        return exercise_extension(out, peer, proc, control, bins, db, svc, call, status, check,
                                  funded, lose_reply, must_reject)

    if scenario == "split":
        from check_desk_split import exercise_split
        return exercise_split(out, peer, proc, control, bins, db, svc, call, status, check, plan, funded)

    if scenario == "activation":
        command = activation_command(out, bins, grant_id, expiry - 60_000, worker_file)
        contract = command["contract"]
        preflight = dict(action="PREFLIGHT", command=command)
        lookup = dict(action="STATUS", grant_id=grant_id, grant_generation=1, desktop_commands=[command])
        changed = dict(command, contract=dict(contract, expires_at_ms=contract["expires_at_ms"] - 1))
        worker_dir = out / "service-status.capital-workers"

        def activations():
            cursor = db.cursor()
            cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
                WHERE stream_id=%s AND event_type='CAPITAL_MANAGEMENT_INSTALLED'
                AND payload->'payload'->'command'->>'action'='ACTIVATE_CONTRACT'""",
                ("domain:" + domain["domain_id"],))
            return [event for (event,) in cursor.fetchall()]

        def review(balance):
            row = call(preflight)
            assert row["status"] == "PREFLIGHTED", row
            assert row["command_id"] == command["command_id"] and row["command_digest"] == cli["_desk_digest"](command)
            assert row["expires_at_ms"] > time.time_ns() // 1_000_000
            assert row["financial_revision"] == balance["source_balance"]["financial_revision"]
            assert len(row["review_sha256"]) == 64 and row["review_sha256"] != row["command_digest"]
            snapshot = call(lookup)
            assert snapshot["status"] == "OK" and snapshot["receipts"] == []
            assert not snapshot["current_contracts"] and not snapshot["workers"]
            assert state() == balance and not activations() and not worker_dir.exists()
            return dict(action="CONFIRM_CONTRACT", command=command, review_sha256=row["review_sha256"])

        assert call(preflight, "other")["status"] == "BLOCKED"
        old = review(funded)
        top = plan(action="ADD_PRINCIPAL", command_id="more-a", allocation_id="a", amount="100")
        assert call(dict(top, action="CONFIRM_CONTRACT"))["status"] == "BLOCKED"
        assert call(top)["status"] == "DURABLE"
        revised = check(900)
        refused = call(old)
        assert refused["status"] == "BLOCKED" and "DESK_CONTRACT_REVIEW_CHANGED" in refused["reason"], refused
        confirm = review(revised)
        assert confirm["review_sha256"] != old["review_sha256"]
        collision = dict(command, contract=dict(contract, contract_id="another-contract"))
        refused = call(dict(preflight, command=collision))
        assert refused["status"] == "BLOCKED" and "CAPITAL_COMMAND_ID_ALREADY_USED" in refused["reason"], refused
        assert call(confirm, "other")["status"] == "BLOCKED"
        for bad in (command, dict(confirm, action="CONFIRM_PRINCIPAL"), dict(confirm, command=changed),
                    dict(confirm, review_sha256=top["review_sha256"]), old):
            assert call(bad)["status"] == "BLOCKED"
        assert check(900) == revised and not activations() and not worker_dir.exists()
        print("PASS read-only preflight, stale funding, changed terms and crossed confirmations blocked", flush=True)

        # Retain the intended command only. No caller receives the activation
        # reply and no confirmation is reissued, including after a cold start.
        saved = out / "activation-command.json"
        save(saved, command)
        lose_reply(call, confirm)
        live = wait_for(status, lambda row: any(w["worker_ready"] and w["worker_pid"] for w in row["workers"]))
        worker, = live["workers"]
        assert worker["strategy_id"] == "A" and worker["error"] is None
        config, = worker_dir.glob("*/worker.json")
        launched = config.stat().st_mtime_ns
        assert live["capital"]["contracts"] == [dict(contract, grant_id=grant_id, grant_generation=1)]
        event, = activations()
        assert event["payload"]["command"] == command
        if worker_file:
            wait_for(status, lambda row: bool(peer.orders))
            order, fills = next(iter(peer.orders.values()))
            assert order["side"] == "BUY" and order["symbol"] == "BTCUSDT" and fills, order
            assert len(peer.submitted) == 1
            print("PASS", worker_file.name, "cash Worker to controlled Binance fill", flush=True)
            return
        assert not peer.submitted
        print("PASS separate confirmation, one durable activation and one ready native Worker, reply dropped", flush=True)

        def inspect(_):
            assert call(lookup, "other")["status"] == "BLOCKED"
            assert call(dict(lookup, desktop_commands=[changed]))["status"] == "BLOCKED"
            query = dict(lookup, desktop_commands=[read(saved)])
            recovered = call(query)
            assert recovered["status"] == "OK" and recovered["current_contracts"] == [contract["contract_id"]]
            assert not recovered["workers"]
            reply, = recovered["receipts"]
            assert reply["status"] == "DURABLE"
            receipt = reply["receipt"]
            assert receipt["command_id"] == command["command_id"] and receipt["event_id"] == event["event_id"]
            assert receipt["command_digest"] == cli["_desk_digest"](command)
            assert receipt["effect"]["contract_id"] == contract["contract_id"]
            after = status()
            assert after["capital"]["contracts"] == live["capital"]["contracts"] and not after["workers"]
            assert after["capital"]["allocated_principal"] == "900" and after["capital"]["source_balance"]["free"] == "9100"
            assert call(query) == recovered and activations() == [event] and not peer.submitted
            assert list(worker_dir.glob("*/worker.json")) == [config] and config.stat().st_mtime_ns == launched
            print("PASS cold STATUS recovers exact activation receipt, no repeat Worker, activation or order", flush=True)

        cold_recovery(out, bins, proc, control, lambda: write_feed(out, "SPOT", None, 250, lead=8, tail=240),
                      lambda: peer.submitted, delayed=False, after_recovery=inspect)
        return

    if scenario == "late-renewal":
        # The STOP window leaves a valid review on disk but no grant installed.
        # Revoke generation 1 before the owner can see generation 2 again.
        next_request = cli["desk_authorization_plan"](svc, status(), command_id="renew-before-revoke",
            now_ms=now, expires_at_ms=now + 900_000)["request"]
        assert next_request["task_limits"] == empty["grant"]["task_limits"]
        assert "max_reinvest_bps" not in next_request
        wider = dict(next_request["task_limits"]["trend"], allow_additional_principal=True)
        must_reject(grant_call, dict(next_request, task_limits=dict(trend=wider)))
        assert check(800)["grant"] == empty["grant"]
        revoke = dict(command_id="revoke", grant_id=grant_id, grant_generation=1, action="REVOKE")
        receipts = dict(action="STATUS", grant_id=grant_id, grant_generation=1,
                        desktop_commands=[request, draw["command"], revoke])
        revoke_reply = None

        def review_then_revoke():
            nonlocal revoke_reply
            waiting = grant_call(next_request)
            assert waiting["status"] == "INCOMPLETE" and waiting["operator_review_recorded"], waiting
            assert waiting["members"][0]["reply"]["status"] == "BLOCKED"
            assert state()["grant"] == empty["grant"]
            result = control("capital", "revoke", data=dict(member, request=revoke))
            assert result["status"] == "OK" and state()["grant"]["revoked"], result
            revoke_reply = result["members"][0]["reply"]

        def redeliver(_):
            before = inactive()
            assert before["grant"] == dict(empty["grant"], revoked=True)
            assert before["allocated_principal"] == "800" and before["source_balance"]["free"] == "9200"
            assert call(receipts, "other")["status"] == "BLOCKED"
            recovered = call(receipts)
            assert recovered["status"] == "OK" and not recovered["workers"] and not recovered["current_contracts"]
            grant, funding, revoked = recovered["receipts"]
            assert grant["status"] == "DURABLE" and grant["receipt"] == grant_receipt
            assert funding == posted and revoked == revoke_reply
            for _ in range(2):
                late = grant_call(next_request)
                assert late["status"] == "INCOMPLETE" and late["operator_review_recorded"], late
                refusal = late["members"][0]["reply"]
                assert refusal["status"] == "BLOCKED" and "revoked grant" in refusal["reason"], refusal
            assert state() == before
            assert approve(first) == grant_receipt and call(draw) == posted
            assert call(stale)["status"] == "BLOCKED"
            assert call(receipts) == recovered
            assert state() == before and not peer.submitted
            print("PASS pre-approved renewal arrives twice after durable revocation, no reactivation", flush=True)

        cold_recovery(out, bins, proc, control, lambda: write_feed(out, "SPOT", None, 250, lead=8, tail=240),
                      lambda: peer.submitted, delayed=False, after_stop=review_then_revoke, after_recovery=redeliver)
        return

    if scenario == "expiry":
        ordinary = plan(action="RETURN_PRINCIPAL", command_id="return-before-expiry", allocation_id="a", amount="800")
        wait_for(lambda: time.time_ns() // 1_000_000, lambda t: t >= expiry, seconds=65)
        expired = wait_for(lambda: state(allow_pending_expiry=True),
                           lambda item: item is not None and item["grant_expired"]
                           and item["source_balance"]["exit_evidence_ready"], seconds=16)
        assert expired["grant"] == empty["grant"] and not expired["grant"]["revoked"]
        assert not expired["source_balance"]["funding_evidence_ready"]
        denial = call(ordinary)
        assert denial["status"] == "BLOCKED", denial.get("reason", denial["status"])
        after = state()
        assert after == expired, [key for key in expired.keys() | after.keys() if expired.get(key) != after.get(key)]
        at = time.time_ns() // 1_000_000
        request = cli["desk_exit_plan"](svc, status(), command_id="exit-expiry", allocation_id="a",
                                       amount="800", now_ms=at, expires_at_ms=at+45000)["request"]
        receipt = exit_call(request)
        assert receipt["status"] == "OK" and receipt == exit_call(request), receipt
        after = inactive()
        assert after["grant"] == expired["grant"] and after["source_balance"]["free"] == "10000"
        assert after["allocated_principal"] == "0" and after["allocations"][0]["free_cash"] == "0"
        assert call(stale)["status"] == "BLOCKED" and state() == after and not peer.submitted
        print("PASS expired grant blocks ordinary return, one explicit exit restores 10000 without renewal", flush=True)
        return

    newer = plan(**spare)
    assert newer["command"] == stale["command"] and newer["review_sha256"] != stale["review_sha256"]
    refusal = call(stale)
    assert refusal["status"] == "BLOCKED" and "DESK_PRINCIPAL_REVIEW_CHANGED" in refusal["reason"], refusal
    original = draw["command"]
    for bad in (dict(original, amount="801"), dict(original, command_id="oversize", amount="1300", allocation_id="b", strategy_id="B"),
                dict(original, command_id="unknown", allocation_id="c", strategy_id="C"),
                dict(original, command_id="owner", allocation_id="manual", strategy_id="desk-tickets")):
        refusal = call(dict(draw, command=bad))
        assert refusal["status"] == "BLOCKED" and "EVIDENCE_REQUIRED" not in refusal["reason"], refusal
        check(800)
    assert call(dict(action="STATUS"), "other")["status"] == "BLOCKED"
    print("PASS 10000 / 3000 / 2000 / 800, manual 9200, grant 2200, task 1200; unauthorized requests blocked", flush=True)
    top = plan(action="ADD_PRINCIPAL", command_id="top-a", allocation_id="a", amount="400")
    assert call(top)["status"] == "DURABLE"
    check(1200)
    returned = plan(action="RETURN_PRINCIPAL", command_id="return-a", allocation_id="a", amount="1200")
    assert returned["command"]["other_cash"] == "0"
    reply = call(returned)
    assert reply["status"] == "DURABLE", reply
    assert call(returned) == reply
    check(0)
    second = plan(action="ALLOCATE", command_id="draw-b", allocation_id="b", strategy_id="B",
                  amount="2000", allow_additional_principal=True, task_id="trend")
    assert call(second)["status"] == "DURABLE"
    funded = check(2000)
    # This return is valid for B right now. A different caller cannot post it,
    # and the original owner cannot reuse the review across a renewal.
    pending_return = plan(action="RETURN_PRINCIPAL", command_id="pending-return-b", allocation_id="b", amount="100")
    refusal = call(pending_return, "other")
    assert refusal["status"] == "BLOCKED" and "PERSONAL_OWNER_REQUIRED" in refusal["reason"], refusal
    assert check(2000) == funded
    renewal = cli["desk_authorization_plan"](svc, status(), command_id="renew",
                                             expires_at_ms=now + 900_000, now_ms=now)
    unsigned = renewal["request"]
    # The ordinary funding ID does not appear in the private approval
    # catalogue. The owner's receipt must stop it consuming generation 2.
    must_reject(grant_call, dict(unsigned, command_id=original["command_id"]))
    assert check(2000)["grant"] == empty["grant"]
    for wrong in ({k: v for k, v in unsigned.items() if k != "principal_source"},
                  dict(unsigned, task_limits=dict(trend=dict(unsigned["task_limits"]["trend"], max_principal="1999"))),
                  dict(unsigned, principal_source=dict(unsigned["principal_source"], rotation_tasks=[]))):
        try:
            grant_call(wrong)
        except subprocess.CalledProcessError:
            assert check(2000)["grant"] == empty["grant"]
        else:
            raise AssertionError("an unusable renewal reserved its generation")
    renewed_receipt = approve(renewal)
    renewed = check(2000)
    assert renewed["grant"] == dict(empty["grant"], grant_generation=2, expires_at_ms=now + 900_000)
    assert call(newer)["status"] == "BLOCKED"
    assert call(pending_return)["status"] == "BLOCKED"
    missing = call(dict(action="STATUS", grant_id=grant_id, grant_generation=1,
                        desktop_commands=[pending_return["command"]]))
    assert missing["status"] == "OK" and missing["receipts"] == []
    assert check(2000) == renewed
    print("PASS top-up, durable full return, redeployment and renewal without activation", flush=True)

    lookup = dict(action="STATUS", grant_generation=2, grant_id=grant_id,
                  desktop_commands=[renewal["request"]])

    history = dict(lookup, grant_generation=1, desktop_commands=[first["request"], original, returned["command"]])

    def verify_history():
        result = call(history)
        assert result["status"] == "OK" and not result["workers"] and not result["current_contracts"]
        original, allocation, full_return = result["receipts"]
        assert original["status"] == "DURABLE" and original["receipt"] == grant_receipt
        assert allocation == posted and full_return == reply

    for invalid in (dict(history, grant_id="unrelated"), dict(history, grant_generation=3),
                    dict(history, desktop_commands=[dict(original, amount="801")]),
                    dict(action="STATUS", grant_generation=1, grant_id=grant_id)):
        assert call(invalid)["status"] == "BLOCKED"
    assert call(history, "other")["status"] == "BLOCKED"

    def books_after(events):
        # The controlled peer produces one RecoveryObserved event per cold start.
        # Revoke advances the same revision once without making any cash posting.
        return [dict(book, financial_revision=book["financial_revision"] + events)
                for book in renewed["allocations"]]

    def balance_after(events):
        prior = renewed["source_balance"]
        return dict(prior, financial_revision=prior["financial_revision"] + events)

    def verify_renewal(restarts):
        result = call(lookup)
        assert result["status"] == "OK" and not result["current_contracts"] and not result["workers"]
        receipt, = result["receipts"]
        assert receipt["status"] == "DURABLE" and receipt["receipt"] == renewed_receipt
        assert call(dict(lookup, grant_generation=1))["status"] == "BLOCKED"
        verify_history()
        recovered = check(2000)
        assert recovered == dict(renewed, allocations=books_after(restarts), source_balance=balance_after(restarts)), (
            restarts, [b["financial_revision"] for b in recovered["allocations"]])

    next_review = cli["desk_authorization_plan"](svc, status(), command_id="renew-rechecked",
                                                expires_at_ms=now + 1_200_000, now_ms=now)
    pending = {}

    def restart(current, count):
        def stopped_review():
            # The stopped owner can prove its current durable grant, but cannot
            # install the next one. Recovery must retain the previous generation.
            if count == 1:
                pending.update(command_id="stopped-approval", expires_at_ms=time.time_ns() // 1_000_000 + 5000)
                stopped = grant_call(dict(next_review["request"], **pending))
                assert stopped["status"] == "INCOMPLETE" and stopped["operator_review_recorded"], stopped

        def refresh():
            if count == 1:
                try:
                    grant_call(next_review["request"])
                except subprocess.CalledProcessError:
                    pass
                else:
                    raise AssertionError("renewal accepted without the owner")
            write_feed(out, "SPOT", None, 250, lead=8, tail=240)

        def inspect(child):
            verify_renewal(3 - count)
            if count > 1:
                # A is now empty and B is funded under a renewed grant.
                # Redelivery of either original command must only acknowledge
                # the old receipt, even after the service lost volatile state.
                before = check(2000)
                assert call(draw, "other")["status"] == "BLOCKED"
                assert call(dict(draw, command=dict(original, amount="801")))["status"] == "BLOCKED"
                assert approve(first) == grant_receipt and call(draw) == posted
                assert check(2000) == before
                print("PASS lost grant and draw replies recovered by STATUS, cold historical retry unchanged", flush=True)
                restart(child, count - 1)
                return
            wait_for(lambda: time.time_ns() // 1_000_000, lambda t: pending["expires_at_ms"] < t, seconds=6)
            request = next_review["request"]
            for changed, extra in ((request, {}),
                                   (request, dict(replace_expired=dict(pending, command_id="not-the-original"))),
                                   (dict(request, principal_limit="2999"), dict(replace_expired=pending))):
                try:
                    grant_call(changed, **extra)
                except subprocess.CalledProcessError:
                    verify_renewal(2)
                else:
                    raise AssertionError("replaced an unproven review or changed its terms")
            replaced = grant_call(request, replace_expired=pending)
            assert replaced["status"] == "OK" and replaced == grant_call(request), replaced
            assert replaced == grant_call(request, replace_expired=pending)
            try:
                grant_call(request, replace_expired=dict(pending, expires_at_ms=pending["expires_at_ms"] - 1))
            except subprocess.CalledProcessError:
                pass
            else:
                raise AssertionError("a retry accepted different evidence")
            updated = check(2000)
            assert updated["allocations"] == books_after(3)
            assert updated["grant"] == dict(renewed["grant"], grant_generation=3,
                                             expires_at_ms=request["expires_at_ms"])
            assert updated["source_balance"] == balance_after(3)
            print("PASS interrupted expired renewal, explicit same-terms review at the original generation", flush=True)
            attempted = dict(action="EXIT_PRINCIPAL", command_id="exit-b", grant_id=grant_id, grant_generation=3,
                             allocation_id="b", amount="2000", other_cash="0", expires_at_ms=time.time_ns() // 1_000_000 + 45000,
                             financial_revision=updated["source_balance"]["financial_revision"])
            assert not updated["source_balance"]["exit_evidence_ready"]
            must_reject(exit_call, attempted)
            assert check(2000) == updated
            revoke = dict(command_id="revoke", grant_id=grant_id, grant_generation=3, action="REVOKE")
            result = control("capital", "revoke", data=dict(member, request=revoke))
            assert result["status"] == "OK", result
            assert control("capital", "revoke", data=dict(member, request=revoke)) == result

            revoked = inactive()
            assert revoked["grant"] == dict(updated["grant"], revoked=True)
            assert revoked["source_balance"] == dict(balance_after(4), funding_evidence_ready=False, exit_evidence_ready=True)
            assert revoked["allocations"] == books_after(4)
            must_reject(grant_call, dict(request, command_id="after-revoke", grant_generation=4,
                                         expires_at_ms=request["expires_at_ms"] + 100000))
            assert call(dict(top, command=dict(top["command"], command_id="revoked", grant_generation=3)))["status"] == "BLOCKED"
            verify_history()
            assert state() == revoked and not peer.submitted
            print("PASS two cold recoveries, durable renewal receipt and exact revoke, no new order", flush=True)
            review_at = time.time_ns() // 1_000_000
            reviewed = cli["desk_exit_plan"](svc, status(), command_id="exit-b", allocation_id="b",
                amount="2000", now_ms=review_at, expires_at_ms=review_at + 60000)
            exit_request = reviewed["request"]
            assert exit_request == dict(attempted, expires_at_ms=review_at + 60000,
                                        financial_revision=revoked["source_balance"]["financial_revision"])
            must_reject(call, exit_request)
            must_reject(exit_call, dict(exit_request, command_id=original["command_id"]))
            must_reject(exit_call, exit_request, credential_revision=member["credential_revision"] + 1)
            must_reject(exit_call, exit_request, principal="other")
            assert call(dict(top, command=exit_request))["status"] == "BLOCKED"
            for wrong in (dict(exit_request, expires_at_ms=review_at), dict(exit_request, expires_at_ms=review_at + 180000),
                          dict(exit_request, grant_generation=2), dict(exit_request, financial_revision=attempted["financial_revision"]),
                          dict(exit_request, amount="2001"), dict(exit_request, amount="0"),
                          dict(exit_request, other_cash="0.00000001"),
                          dict(exit_request, allocation_id="a"), dict(exit_request, destination="a")):
                must_reject(exit_call, wrong)
            assert state() == revoked
            exit_reply = exit_call(exit_request)
            assert exit_reply["status"] == "OK", exit_reply
            assert exit_reply == exit_call(exit_request)
            receipt = exit_reply["members"][0]["reply"]
            assert receipt["status"] == "DURABLE" and receipt["receipt"]["effect"]["returned_principal"] == "2000"
            exit_lookup = dict(lookup, grant_generation=3, desktop_commands=[exit_request])
            must_reject(exit_call, dict(exit_request, amount="1999"))

            def verify_exit():
                after = inactive()
                assert after["grant"] == revoked["grant"] and after["source_balance"]["free"] == "10000"
                assert after["allocated_principal"] == "0" and after["task_committed"].get("trend", "0") == "0"
                assert not after["source_balance"]["funding_evidence_ready"]
                assert len(after["allocations"]) == 2 and all(b["free_cash"] == "0" for b in after["allocations"])
                assert call(exit_lookup)["receipts"] == [receipt]
                assert exit_reply == exit_call(exit_request) and state() == after
                verify_history()
                assert not peer.submitted

            verify_exit()
            print("PASS reviewed revoked exit to original desk, 10000 restored without new authority", flush=True)

            def check_stopped():
                assert not state()["source_balance"]["exit_evidence_ready"]

            def refresh_after_exit():
                # This approval already exists. An offline retry can confirm
                # the review but cannot claim a new durable owner receipt.
                retry = exit_call(exit_request)
                assert retry["status"] == "INCOMPLETE" and retry["operator_review_recorded"]
                assert "reply" not in retry["members"][0]
                write_feed(out, "SPOT", None, 250, lead=8, tail=240)

            cold_recovery(out, bins, child, control, refresh_after_exit, lambda: peer.submitted, delayed=False,
                          after_recovery=lambda _: verify_exit(), after_stop=check_stopped)
            print("PASS exit persisted through another STOP and cold recovery, no new order", flush=True)

        cold_recovery(out, bins, current, control, refresh,
                      lambda: peer.submitted, delayed=False, after_recovery=inspect, after_stop=stopped_review)

    verify_renewal(0)
    restart(proc, 2)


def run_fixture(args, fixture, switches):
    retirement = Retirement("flat")
    retirement.peer = Peer
    if args.scenario == "sibling-exit":
        retirement.peer = ParallelPeer
    elif args.scenario in PARALLEL_PEERS:
        retirement.peer = PARALLEL_PEERS[args.scenario]
    elif args.scenario in {"settlement-cut", "overlap-cut"}:
        from check_desk_settlement import OverlapPeer, SettlementPeer
        retirement.peer = OverlapPeer if args.scenario == "overlap-cut" else SettlementPeer
    elif args.scenario in {"grant-mixed", "order-overlap"} or args.concurrent_manual:
        from check_desk_mixed_grants import MixedPeer
        retirement.peer = MixedPeer
    observer = args.transfer_observer
    args.transfer_depth = observer
    if not observer and args.scenario in {"transfer-revoke", "inventory-exit"}:
        from spot_transfer_observer import TransferDepth
        args.transfer_depth = TransferDepth()
    with tempfile.TemporaryDirectory() as folder, patch.object(subprocess, "Popen", FixtureProcess), (
        args.transfer_depth.feeds if args.transfer_depth else nullcontext()
    ):
        root = Path(folder) / "owner-fixture"
        root.mkdir()
        replacement = observer.replacement if observer else None
        original = replacement.original(root, args.pg_bin) if replacement else database(root, args.pg_bin)
        with original as db, fixture:
            with supervised(args, root, "SPOT", "graph", retirement=retirement) as (out, peer, proc, _, _, control, env):
                if isinstance(peer, ReceiptPeer):
                    peer.custody_dir = Path(folder) / "custody"
                    peer.custody_dir.mkdir()
                with patch.dict(os.environ, env):
                    exercise(out, peer, proc, control, args.bin_dir, args.scenario, db, args.split_risk,
                             args.worker_file, args.renewal_boundary or args.extension_boundary, switches,
                             concurrent_manual=args.concurrent_manual, manual_fill=args.manual_fill,
                             manual_restarts=args.manual_restarts, transfer_observer=observer,
                             transfer_depth=args.transfer_depth)
                    if isinstance(peer, ReceiptPeer):
                        from check_desk_receipt_replay import replay
                        assert proc.poll() is not None
                        if args.scenario == "parallel-receipt-revoke":
                            return replay(args, out, peer, env, peer.revoke_witness, "late-revoke")
                        if args.scenario == "parallel-receipt-manual-cut":
                            return replay(args, out, peer, env, peer.manual_cut_witness, "without-late-manual")
                        if args.scenario == "parallel-receipt-manual":
                            return replay(args, out, peer, env, peer.manual_witness, "late-manual")
                        if args.scenario == "parallel-receipt-principal":
                            return replay(args, out, peer, env, peer.late_witness, "late-principal")
                        witness = peer.interrupted_witness if isinstance(peer, LostReceiptPeer) else peer.early_witness
                        replay(args, out, peer, env, witness, "without-B")
                        if args.scenario == "parallel-receipts":
                            replay(args, out, peer, env, peer.final_witness, "with-B")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Controlled desk verification requires Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path)
    parser.add_argument("pg_bin", type=Path)
    parser.add_argument("--scenario", choices=("lifecycle", "late-renewal", "expiry", "activation", "split", "extension", "extension-workers", "extension-cut", "extension-proof", "takeover", "takeover-stale", "task-addition", "grant-switches", "grant-mixed", "order-overlap", "overlap-cut", *PARALLEL_PEERS, "settlement-cut", "auto-renew", "revoked-exit", "sibling-exit", "transfer-revoke", "inventory-exit"),
                        default="lifecycle")
    parser.add_argument("--deferred-receipts", action="store_true",
                        help="Reveal all four original ACKs after the late fee and lose the durable settlement reply")
    parser.add_argument("--expect-legacy-principal-block", action="store_true",
                        help="Verify refusal on a controlled archive reader predating later allocation support")
    parser.add_argument("--split-risk", choices=("statistics", "account"),
                        help="Seed the split fixture with statistics only or active account loss limits")
    parser.set_defaults(personal=True, pool_fixture=True,
                        second_spot=False, supervised_reader=True, full_desk=True)
    parser.add_argument("--worker-file", type=Path)
    parser.add_argument("--transfer-observer", type=Path)
    parser.add_argument("--observer-pin")
    parser.add_argument("--transfer-output", type=Path)
    parser.add_argument("--replace-transfer-journal", action="store_true",
                        help="Replace the stopped synthetic Spot database from a parent-held transfer capture")
    parser.add_argument("--parallel-switches", action="store_true",
                        help="Run parallel-equal in four separate controlled Grant configurations")
    parser.add_argument("--concurrent-manual", action="store_true",
                        help="Hold one synthetic manual GTC across the first extension with two active Workers")
    parser.add_argument("--manual-restarts", action="store_true",
                        help="Keep both Tasks funded across two post-fill controlled Service restarts")
    parser.add_argument("--manual-fill", action="store_true",
                        help="Fill one synthetic manual Spot IOC while both Tasks are funded")
    parser.add_argument("--renewal-boundary", choices=("before-ipc", "after-receipt", "cancel-pending", "stop-pending",
                                                       "two-occurrences", "cancel-after-receipt"))
    args = parser.parse_args()
    if args.deferred_receipts and (args.scenario != "parallel-receipt-revoke" or args.expect_legacy_principal_block):
        parser.error("--deferred-receipts requires parallel-receipt-revoke with a current reader")
    inputs = args.transfer_observer, args.observer_pin, args.transfer_output
    if any(inputs) or args.replace_transfer_journal:
        if args.scenario != "transfer-revoke" or not all(inputs):
            parser.error("Use transfer-revoke with an observer, pin and new output directory")
        from spot_transfer_observer import TransferObserver
        args.transfer_observer = TransferObserver(*inputs)
        if args.replace_transfer_journal:
            from spot_transfer_journal import JournalReplacement
            args.transfer_observer.replacement = JournalReplacement(args.transfer_observer)
    if args.expect_legacy_principal_block and args.scenario not in (
            "parallel-receipt-principal", "parallel-receipt-manual", "parallel-receipt-revoke"):
        parser.error("--expect-legacy-principal-block requires a principal, manual ACK or revoke receipt scenario")
    if args.parallel_switches and args.scenario != "parallel-equal":
        parser.error("--parallel-switches requires --scenario parallel-equal")
    if args.manual_restarts and not args.manual_fill:
        parser.error("--manual-restarts requires --manual-fill")
    if args.manual_fill and args.scenario != "grant-mixed":
        parser.error("--manual-fill requires --scenario grant-mixed")
    if args.concurrent_manual and args.scenario != "extension-workers":
        parser.error("--concurrent-manual requires --scenario extension-workers")
    if args.renewal_boundary and args.scenario != "auto-renew":
        parser.error("--renewal-boundary requires --scenario auto-renew")
    args.private_desk_operator = args.scenario in {"extension", "extension-workers", "extension-cut", "extension-proof", "takeover", "takeover-stale", "task-addition", "grant-switches", "grant-mixed", "order-overlap", "overlap-cut", *PARALLEL_PEERS, "settlement-cut", "auto-renew", "revoked-exit", "sibling-exit", "transfer-revoke", "inventory-exit"}
    args.extension_boundary = None
    if args.worker_file and args.scenario != "activation":
        parser.error("--worker-file requires --scenario activation")
    fixture = nullcontext()
    if args.scenario in {"extension-cut", "extension-proof"}:
        from contextlib import closing
        from desk_extension_boundary import ExtensionBoundary
        args.extension_boundary = ExtensionBoundary(hold_proof=args.scenario == "extension-proof")
        fixture = closing(args.extension_boundary)
    if args.split_risk:
        if args.scenario != "split":
            parser.error("--split-risk requires --scenario split")
        from check_desk_split import split_fixture
        fixture = split_fixture(args.split_risk)
    args.bin_dir = args.bin_dir.resolve()
    if (args.bin_dir.parent / "REJECTED.md").exists():
        parser.error("Rejected controlled snapshot or build target")
    # A disabled deadline can only be selected at opening. Use a fresh owner,
    # private operator and database for each independent combination.
    cases = [None]
    if args.scenario in {"grant-switches", "grant-mixed", "settlement-cut"} or args.parallel_switches:
        cases = [(True, True), (True, False), (False, True)]
        if args.scenario in {"grant-mixed", "settlement-cut"} or args.parallel_switches:
            cases.append((False, False))
    for switches in cases:
        run_fixture(args, fixture, switches)
    if args.transfer_observer and not args.transfer_observer.replacement:
        args.transfer_observer.restore()
