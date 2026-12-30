"""Desktop-only Paper actions. Never dispatch a retired MCP tool or authorize a send on recovery."""
from __future__ import annotations

import json
from pathlib import Path
import re
from tempfile import TemporaryDirectory
import time

from funding_bridge import _digest, _document, make_context, runtime_cli


_REF = re.compile(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,127}")
_SHA = re.compile(r"[a-f0-9]{64}")
_KINDS = {"paper_activate": "CONTINUOUS", "paper_once": "SINGLE_EXECUTION"}


def _paper(ctx):
    if ctx["environment"] != "paper" or ctx["svc"]["mode"] != "PAPER":
        raise ValueError("LANE_MODE_NOT_PAPER")
    path = ctx["lane"] / "control.json"
    control = _document(path)
    svc = ctx["svc"]
    domain = svc["domain"]
    if (control["mode"] != "PAPER" or control["principal"] != ctx["principal"]
            or control["scope"] != f"{domain['venue']}-{domain['instrument']}"
            or control["timeline"] != svc["timeline"] or control["control_token"] != svc["control_token"]
            or control["control_addr"] != svc["bind"] or control["boot_file"] != svc["boot_file"]
            or _document(ctx["lane"] / "service.json") != svc):
        raise ValueError("PAPER_LANE_CHANGED")
    return control


def _approvals(ctx, control, *, consumed=None):
    svc = ctx["svc"]
    if svc.get("allow_auto_recovery") is not True or not (svc.get("recovery") or {}).get("approval_file"):
        return {}
    path = Path(svc["recovery"]["approval_file"])
    store = _document(path if path.is_absolute() else ctx["lane"] / path)
    rows = store.get("approvals")
    if store.get("schema") != "myrmeon-recovery-approval-store/1" or not isinstance(rows, list):
        raise ValueError("PAPER_RECOVERY_STORE_INVALID")
    risk = svc["domain"]["risk_domain"]
    now = time.time_ns()
    selected, seen = {}, set()
    for row in rows:
        ref = row.get("approval_ref")
        if not isinstance(ref, str) or not _REF.fullmatch(ref):
            continue
        if ref in seen:
            raise ValueError("PAPER_RECOVERY_STORE_INVALID")
        seen.add(ref)
        if (row.get("scope") != control["scope"] or row.get("mode") != "PAPER"
                or row.get("risk_domain") != risk or row.get("stream_id") != "domain:" + risk
                or row.get("purpose", "ECONOMIC_RECOVERY") != "ECONOMIC_RECOVERY"):
            continue
        used, limit, expiry = row.get("used", 0), row.get("max_uses", 1), row.get("expires_at_ns")
        if type(used) is not int or type(limit) is not int or type(expiry) is not int or not 0 <= used <= limit:
            continue
        if consumed is not None:
            if used and row.get("consumed_by_command") == consumed:
                selected[ref] = row
        elif used < limit and now < expiry < 2**63:
            selected[ref] = row
    return selected


def _target(program):
    """Both approved single routes pin one positive Spot IOC target at best ask."""
    rules = program.get("rules") or []
    rule = rules[0] if isinstance(rules, list) and len(rules) == 1 and isinstance(rules[0], dict) else {}
    action = rule.get("action") or {}
    qty = action.get("quantity") if isinstance(action, dict) else None
    if not isinstance(qty, dict):
        raise ValueError("PAPER_SINGLE_TARGET_INVALID")
    value = qty.get("value")
    if (rule.get("when") != {"kind":"ALWAYS"} or action.get("kind") != "TARGET_POSITION_IOC"
            or action.get("price_offset_bps") != 0 or qty.get("kind") != "CONST"
            or not isinstance(value, str) or not re.fullmatch(r"[0-9]{1,18}(?:[.][0-9]{1,8})?", value)
            or not value.strip("0.")):
        raise ValueError("PAPER_SINGLE_TARGET_INVALID")
    return value


def _prepared(ctx, *, reading=False):
    rows = [g for g in ctx["svc"].get("execution_authorizations", []) if g.get("single_execution")]
    if len(rows) != 1:
        raise ValueError("PAPER_SINGLE_UNAVAILABLE")
    grant, = rows
    identity = grant["single_execution"]
    execution = dict(execution_id=identity["id"], manifest_digest=grant["manifest_digest"],
                     program_digest=grant["program_digest"])
    state = ctx["paper_status"].get("single_execution") or {}
    if (state.get("strategy_id") != grant["strategy_id"] or any(state.get(k) != v for k, v in execution.items())
            or not reading and (state.get("state") != "PREPARED" or state.get("ready_to_arm") is not True)):
        raise ValueError("PAPER_SINGLE_UNAVAILABLE")
    from myrmeon_mcp_policy import GrantStore, PolicyError

    path, principal = ctx["bridge"]._ai_permission_binding()
    if (principal != ctx["principal"] or identity["principal"] != principal
            or not re.fullmatch(r"[A-Za-z0-9_.-]{1,96}", execution["execution_id"])
            or _digest(identity["paper_program"]) != execution["program_digest"]
            or not all(_SHA.fullmatch(execution[key]) for key in ("manifest_digest", "program_digest"))):
        raise ValueError("PAPER_SINGLE_MISMATCH")
    # Operator STATUS already authenticates the lane. A durable decision bound
    # to the original arm deadline needs no new permission to execute.
    if reading and state.get("state") == "DECIDED" and type(state.get("armed_until_ns")) is int:
        return dict(execution, expires_at_ns=state["armed_until_ns"]), _target(identity["paper_program"])
    try:
        approval = GrantStore(path, principal).authorize(
            ("execute_once",), execution=dict(execution, lane=ctx["svc"]["timeline"]))
    except PolicyError as error:
        raise ValueError("PAPER_SINGLE_PERMISSION_REQUIRED") from error
    return dict(execution, expires_at_ns=approval["expires_at_ns"]), _target(identity["paper_program"])


def _send_open(state):
    return (state.get("economic_restore_complete") is True and state.get("stopped") is False
            and state.get("gateway_stopped") is False
            and state.get("send_control") in ("AUTHORIZED", "SCOPED_RESTART_AUTHORIZED"))


def resolve(bridge, account_id):
    lane, path, summary, svc = bridge._paper_lane({"lane_id": account_id})
    ctx = make_context(bridge, lane, runtime_cli(bridge), svc, "paper", account_id, summary["principal"])
    control = _paper(ctx)
    state = bridge._control("--config", str(path), "--action", "status", timeout=8)
    if state.get("mode") != "PAPER" or state.get("scope") != control["scope"] or not state.get("writer_instance_id"):
        raise ValueError("PAPER_STATUS_UNVERIFIED")
    ctx.update(paper_status=state, contracts=[], approvals=[], paper_actions=[], paper_book_actions={})
    if state.get("economic_restore_complete") is True:
        try:
            ctx["approvals"] = sorted(_approvals(ctx, control))
        except (OSError, KeyError, ValueError, TypeError, AttributeError):
            pass  # Missing or invalid recovery evidence grants no action.
        if ctx["approvals"]:
            ctx["paper_actions"].append("paper_recovery")
    if _send_open(state):
        try:
            ctx["contracts"] = [_prepared(ctx)[0]["execution_id"]]
        except (OSError, ValueError, KeyError, TypeError, bridge.BridgeFault):
            pass
        if ctx["contracts"]:
            ctx["paper_actions"].append("paper_once")
        cap = ctx["status"].get("capital") or {}
        grant = cap.get("grant") or {}
        if (ctx["status"].get("status") == "OK" and cap.get("projection") == "DURABLE"
                and grant.get("principal") == ctx["principal"] and grant.get("revoked") is False
                and type(grant.get("expires_at_ms")) is int and grant["expires_at_ms"] > ctx["now_ms"]):
            try:
                approvals = _contract_approvals(ctx, grant)
            except (ValueError, OSError, TypeError, KeyError, AttributeError):
                return ctx
            active = {c["strategy_id"] for c in cap["contracts"]}
            for row in cap["allocations"]:
                strategy, allocation = row["strategy_id"], row["allocation_id"]
                actions = [action for action, kind in _KINDS.items()
                           if (strategy, allocation, kind) in approvals]
                if strategy not in active and actions:
                    ctx["paper_book_actions"][allocation] = ["contract_check", *actions]
    return ctx


def _contract_approvals(ctx, grant):
    """This lane has no managed installations. Each allocation needs its own operator approval."""
    svc = ctx["svc"]
    management = svc.get("strategy_management") or {}
    if (svc["mode"] != "PAPER" or svc["domain"]["product"] != "SPOT" or svc.get("allocations")
            or (svc.get("recovery") or {}).get("ordinary_paper_restart") is not True
            or svc.get("interval_paper") or svc["domain"].get("spot_instruments")
            or svc.get("execution_authorizations") or management.get("managed_strategies") != []
            or management.get("principal") != ctx["principal"]):
        raise ValueError("PAPER_CONTRACT_SCOPE_INVALID")
    path = Path(management["approvals_file"])
    store = _document(path)
    if store.get("schema") != "myrmeon-mcp-approvals/1" or not isinstance(store.get("approvals"), list):
        raise ValueError("PAPER_APPROVAL_STORE_INVALID")
    binding = dict(principal=ctx["principal"], mode="PAPER", scope="capital_use", service_sha256=_digest(svc),
                   grant_id=grant["grant_id"], grant_generation=grant["grant_generation"])
    kinds = {"capital_activate_contract": "CONTINUOUS", "submit_single_contract": "SINGLE_EXECUTION"}
    selected, seen = {}, set()
    now = time.time_ns()
    for row in store["approvals"]:
        ref = row.get("approval_ref")
        if not isinstance(ref, str) or ref in seen:
            raise ValueError("PAPER_APPROVAL_STORE_INVALID")
        seen.add(ref)
        if any(row.get(k) != v for k, v in binding.items()) or row.get("action") not in kinds:
            continue
        approved_by = row.get("approved_by")
        if (row.get("used") is not False or type(row.get("grant_generation")) is not int
                or type(row.get("expires_at_ns")) is not int or not now < row["expires_at_ns"] < 2**63
                or not isinstance(approved_by, str) or approved_by.strip() in ("", "self", "mcp", ctx["principal"])
                or not _REF.fullmatch(ref)):
            continue
        key = (row["strategy_id"], row["allocation_id"], kinds[row["action"]])
        selected[key] = None if key in selected else row
    return {k: row for k, row in selected.items() if row is not None}


def _artifact(ctx, approval):
    scope = {k: ctx["svc"]["domain"][k] for k in ("venue", "product", "instrument")}
    manifest = approval["manifest"]
    if manifest["strategy_id"] != approval["strategy_id"] or "PAPER" not in manifest["mode_compat"]:
        raise ValueError("CONTRACT_ARTIFACT_MISMATCH")
    request = dict(schema="myrmeon-manifest-validation-request/1", manifest=manifest,
                   program=approval["program"], execution_scope=scope)
    validation = ctx["cli"].native("examples/validate_strategy_manifest", request=request, timeout=10)
    if validation.get("ok") is not True:
        raise ValueError("CONTRACT_VALIDATION_FAILED")
    digests = {v["name"]: v["sha256"] for v in validation["digests"]["values"]}
    if any(digests[k] != approval[k + "_digest"] for k in ("manifest", "program")):
        raise ValueError("CONTRACT_ARTIFACT_MISMATCH")
    return dict(instrument=scope["instrument"], manifest=manifest, program=approval["program"]), digests


def _contract(ctx, params, command_id):
    action = params["action"]
    kind = _KINDS.get(action, params.get("contract_kind"))
    required = {"action", "strategy_id", "expires_at_ms"}
    if action == "contract_check":
        required.add("contract_kind")
    if (set(params) - {"allocation_id"} != required or kind not in _KINDS.values()
            or not re.fullmatch(r"[1-9][0-9]{0,15}", params["expires_at_ms"])):
        raise ValueError("CONTRACT_INPUT_INVALID")
    expiry = int(params["expires_at_ms"])
    strategy = params["strategy_id"]
    cap = ctx["status"].get("capital") or {}
    grant = cap.get("grant") or {}
    if (ctx["status"]["status"] != "OK" or cap.get("projection") != "DURABLE" or cap.get("pending")
            or grant.get("revoked") is not False or grant.get("principal") != ctx["principal"]
            or type(grant.get("expires_at_ms")) is not int or not ctx["now_ms"] < expiry <= grant["expires_at_ms"]):
        raise ValueError("CONTRACT_GRANT_INVALID")
    changes = dict(strategy_id=strategy, contract_kind=kind, expires_at_ms=str(expiry),
                   instrument=ctx["svc"]["domain"]["instrument"], asset=ctx["svc"]["quote"])
    if "allocation_id" not in params and action == "contract_check":
        if ctx["environment"] == "paper":
            raise ValueError("CONTRACT_ALLOCATION_REQUIRED")
        if (strategy not in [s for ids in grant["principal_source"]["strategies_by_task"].values() for s in ids]
                or changes["instrument"] not in grant["instruments"]):
            raise ValueError("CONTRACT_STRATEGY_MISMATCH")
        if any(row["strategy_id"] == strategy for row in cap["allocations"]):
            raise ValueError("CONTRACT_ALLOCATION_REQUIRED")
        return None, dict(changes, check="PLAN_ONLY"), _digest(grant)
    matches = [row for row in cap["allocations"] if row["allocation_id"] == params.get("allocation_id")]
    if len(matches) != 1 or matches[0]["strategy_id"] != strategy:
        raise ValueError("CONTRACT_ALLOCATION_MISMATCH")
    if any(c["strategy_id"] == strategy or c["allocation_id"] == params["allocation_id"] for c in cap["contracts"]):
        raise ValueError("CONTRACT_ALREADY_REGISTERED")
    approval = _contract_approvals(ctx, grant).get((strategy, params["allocation_id"], kind))
    if not approval or expiry * 1_000_000 > approval["expires_at_ns"]:
        raise ValueError("PAPER_CONTRACT_APPROVAL_REQUIRED")
    definition, digests = _artifact(ctx, approval)
    execution = command_id if kind == "SINGLE_EXECUTION" else None
    contract = dict(allocation_id=params["allocation_id"], strategy_id=strategy, generation=1,
                    contract_id=command_id, execution_id=execution, kind=kind, expires_at_ms=expiry,
                    manifest_digest=digests["manifest"], program_digest=digests["program"],
                    config_digest=_digest(definition), definition=definition)
    changes.update(check="PREFLIGHTED", allocation_id=params["allocation_id"], contract_id=command_id,
                   fee_bps=str(ctx["svc"]["fee_bps"]),
                   strategy_version=definition["manifest"]["strategy_version"])
    if execution:
        changes.update(execution_id=execution, target_quantity=_target(definition["program"]))
    else:
        # Continuous rules need not have a single fixed target.
        try:
            changes["target_quantity"] = _target(definition["program"])
        except ValueError:
            changes["target_quantity"] = "PROGRAM"
    return dict(action="ACTIVATE_CONTRACT", command_id=command_id, contract=contract,
                grant_id=grant["grant_id"], grant_generation=grant["grant_generation"]), changes, _digest(approval)


def _plan(ctx, params, command_id):
    action = params["action"]
    plan = dict(command_id=command_id, input=params)
    if ctx["environment"] == "paper":
        control = _paper(ctx)
        state = ctx["paper_status"]
        plan["writer"] = state["writer_instance_id"]
        if action == "paper_recovery":
            if (set(params) != {"action", "approval_id", "reason"} or not params["reason"].strip()
                    or len(params["reason"]) > 240 or state.get("economic_restore_complete") is not True):
                raise ValueError("PAPER_RECOVERY_INPUT_INVALID")
            ref = params["approval_id"]
            approval = _approvals(ctx, control).get(ref)
            if not approval:
                raise ValueError("PAPER_RECOVERY_APPROVAL_REQUIRED")
            plan.update(approval_digest=_digest(approval), stopped=state["stopped"], sending=state["send_control"])
            return plan, dict(approval_id=ref, reason=params["reason"], scope=control["scope"],
                              stop=str(state["stopped"]).upper(), sending=state["send_control"],
                              expires_at_ms=str(approval["expires_at_ns"] // 1_000_000))
        if action != "contract_check" and not _send_open(state):
            raise ValueError("PAPER_SEND_CLOSED")
        if action == "paper_once" and "execution_id" in params:
            request, qty = _prepared(ctx)
            if set(params) != {"action", "execution_id"} or params["execution_id"] != request["execution_id"]:
                raise ValueError("PAPER_SINGLE_MISMATCH")
            plan.update(prepared=request)
            return plan, dict(execution_id=params["execution_id"], target_quantity=qty,
                              instrument=ctx["svc"]["domain"]["instrument"], asset=ctx["svc"]["quote"],
                              fee_bps=str(ctx["svc"]["fee_bps"]), strategy_id=state["single_execution"]["strategy_id"],
                              expires_at_ms=str(request["expires_at_ns"] // 1_000_000))
    elif (action != "contract_check" or ctx["environment"] != "live" or not ctx.get("operator")
          or ctx["svc"]["mode"] != "LIVE_CONTROLLED" or "allocation_id" in params):
        raise ValueError("LANE_MODE_NOT_PAPER")
    if action not in {*_KINDS, "contract_check"}:
        raise ValueError("CONTRACT_INPUT_INVALID")
    command, changes, binding = _contract(ctx, params, command_id)
    return dict(plan, command=command, approval_digest=binding), changes


def build(ctx, params, command_id, expires_at_ms):
    plan, changes = _plan(ctx, params, command_id)
    if plan.get("command"):
        reply = ctx["call"](dict(action="PREFLIGHT", command=plan["command"]))
        if (reply.get("status") != "PREFLIGHTED" or reply.get("command_id") != command_id
                or reply.get("command_digest") != _digest(plan["command"])
                or type(reply.get("expires_at_ms")) is not int or reply["expires_at_ms"] <= ctx["now_ms"]):
            raise ValueError("CONTRACT_PREFLIGHT_REFUSED")
        plan.update(command_digest=reply["command_digest"],
                    preflight_expires_at_ms=min(reply["expires_at_ms"], int(params["expires_at_ms"])))
        changes["preflight_expires_at_ms"] = str(reply["expires_at_ms"])
    return plan, changes


def revalidate(ctx, plan):
    # Never refresh the native preflight during confirmation. The original
    # command must still match the service's short-lived, boot-bound entry.
    current, _ = _plan(ctx, plan["input"], plan["command_id"])
    if (current != {k: v for k, v in plan.items() if k not in ("command_digest", "preflight_expires_at_ms")}
            or plan.get("command") and plan["preflight_expires_at_ms"] <= ctx["now_ms"]):
        raise ValueError("CONTRACT_REVIEW_STALE")


def _recovered(state):
    stopped = str(state["stopped"]).upper()
    return dict(status="DURABLE", message=f"ECONOMIC_RECOVERY · STOP={stopped} · SEND={state['send_control']}")


def _decision(reply):
    state = reply.get("state")
    if state in ("ARMED", "AWAITING_JOURNAL", "AWAITING_SEND_GRANT_OR_WORKER", "SEND_GATE_CLOSED"):
        return dict(status="PENDING", message=state)
    if state == "DECIDED":
        disposition = ((reply.get("receipt") or {}).get("disposition") or {}).get("disposition")
        if disposition in ("REJECTED", "CONFLICT"):
            return dict(status="DURABLE", message="DECISION_REJECTED")
        if disposition in ("ACCEPTED", "DUPLICATE", "NO_ORDER"):
            return dict(status="DURABLE", message="NO_ORDER" if disposition == "NO_ORDER" else "DECIDED")
    return dict(status="UNKNOWN")


def submit(ctx, plan):
    params, command_id = plan["input"], plan["command_id"]
    if params["action"] == "contract_check":
        return dict(status="DURABLE", message="CONTRACT_CHECKED" if plan["command"] else "PLAN_ONLY")
    # The bridge has just called revalidate, including native artifact validation.
    # Reassert the environment immediately before any write.
    _paper(ctx)
    lane = ctx["lane"]
    args = ["--config", str(lane / "control.json"), "--command-id", command_id]
    if params["action"] == "paper_recovery":
        reply = ctx["bridge"]._control(*args, "--action", "recover", "--approval", params["approval_id"],
                                       "--reason", params["reason"], timeout=12)
        if reply.get("status") == "BLOCKED":
            return dict(status="REJECTED")
        if (reply.get("status") != "RECOVERED" or reply.get("command_id") != command_id
                or reply.get("approval_ref") != params["approval_id"] or reply.get("stop_file_removed") is not False
                or reply.get("economic_restore_complete") is not True):
            return dict(status="UNKNOWN")
        return _recovered(dict(stopped=ctx["paper_status"]["stopped"], send_control=reply["send_control"]))
    if "prepared" in plan:
        with TemporaryDirectory(dir=lane) as temp:
            path = Path(temp) / "request.json"
            path.write_text(json.dumps(plan["prepared"]), encoding="utf8")
            reply = ctx["bridge"]._control(*args, "--action", "arm-single-execution", "--request", str(path), timeout=12)
        if reply.get("status") == "REJECTED":
            return dict(status="REJECTED")
        if (reply.get("status") != "OK" or any(reply.get(k) != plan["prepared"][k]
                for k in ("manifest_digest", "program_digest", "execution_id"))):
            return dict(status="UNKNOWN")
        return _decision(reply)
    reply = ctx["call"](plan["command"])
    if reply.get("status") in ("BLOCKED", "REJECTED"):
        return dict(status="REJECTED")
    receipt = reply.get("receipt") or {}
    if receipt.get("command_id") != command_id or receipt.get("command_digest") != plan["command_digest"]:
        return dict(status="UNKNOWN")
    return dict(reply, message="CONTRACT_REGISTERED" if reply.get("status") == "DURABLE" else "AWAITING_JOURNAL")


def status(ctx, plan):
    """Read original evidence only. Re-arming or activating could restart a failed Worker."""
    params = plan["input"]
    if params["action"] == "paper_recovery":
        rows = _approvals(ctx, _paper(ctx), consumed=plan["command_id"])
        if params["approval_id"] in rows:
            return _recovered(ctx["paper_status"])
    elif "prepared" in plan:
        _paper(ctx)
        try:
            if _prepared(ctx, reading=True)[0] == plan["prepared"]:
                return _decision(ctx["paper_status"]["single_execution"])
        except ValueError:
            pass
    elif plan.get("command") and params["action"] != "contract_check":
        _paper(ctx)
        command = plan["command"]
        cap = ctx["status"].get("capital") or {}
        grant = cap.get("grant") or {}
        if (grant.get("principal") == ctx["principal"] and grant.get("grant_id") == command["grant_id"]
                and grant.get("grant_generation") == command["grant_generation"]):
            for contract in cap.get("contracts", []):
                if not all(contract.get(k) == v for k, v in command["contract"].items()):
                    continue
                if cap.get("projection") != "DURABLE":
                    return dict(status="PENDING", message="AWAITING_JOURNAL")
                if execution := contract["execution_id"]:
                    reply = ctx["call"](dict(action="STATUS", grant_id=command["grant_id"],
                                             grant_generation=command["grant_generation"], execution_id=execution))
                    if reply.get("status") == "OK" and reply.get("execution_id") == execution:
                        decision = _decision(reply)
                        if decision["status"] != "UNKNOWN":
                            return dict(status="DURABLE", message=decision["message"])
                workers = [w for w in ctx["status"].get("workers", []) if w["strategy_id"] == contract["strategy_id"]]
                message = "CONTRACT_WORKER_PENDING"
                if len(workers) == 1:
                    if workers[0].get("error"):
                        message = "CONTRACT_WORKER_FAILED"
                    elif workers[0].get("worker_ready") is True:
                        message = "CONTRACT_WORKER_READY"
                return dict(status="DURABLE", message=message)
    return dict(status="UNKNOWN")
