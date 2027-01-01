"""Desktop-only funding reviews. The original service remains the only economic writer."""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory
import time
from uuid import uuid4

from operator_live import Operator, _stop_binding, _stop_writer, account_workspace, read_account_status


_ID = re.compile(r"desk-[0-9a-f]{32}")
_DIGEST = re.compile(r"[0-9a-f]{64}")
_CAPITAL = {"authorize", "renew", "revoke", "allocate", "add", "split", "return", "exit", "exit_position", "transfer_position"}
_OWNER_RISK = {"risk_set", "risk_disable", "risk_resume"}
_RISK = _OWNER_RISK | {"risk_select"}
_PAPER = {"contract_check", "paper_recovery", "paper_activate", "paper_once"}
_TEXT = {"action", "allocation_id", "strategy_id", "task_id", "amount",
         "scope", "metric", "value", "reason", "contract_id",
         "execution_id", "approval_id", "grant_id", "max_principal", "task_limit",
         "expires_at_ms", "contract_kind", "max_cumulative_notional",
         "instrument", "asset", "quantity", "financial_revision"}
_FLAGS = {"allow_additional_principal", "allow_rotation"}
_TTL_MS = 120_000


def _now():
    return time.time_ns() // 1_000_000


def _digest(data):
    return hashlib.sha256(json.dumps(data, sort_keys=True, allow_nan=False, ensure_ascii=False,
                                     separators=(",", ":")).encode()).hexdigest()


def runtime_cli(bridge):
    # Import the same installed runtime and binaries as the existing operator.
    return Operator(bridge.ROOT, bridge.ROOT).cli()


def _document(path):
    if not path.is_absolute() or path.resolve(strict=True) != path or path.stat().st_size > 4 << 20:
        raise ValueError("FUNDING_BINDING_INVALID")
    row = json.loads(path.read_text(encoding="utf-8-sig"))
    if not isinstance(row, dict):
        raise ValueError("FUNDING_RECORD_INVALID")
    return row


def make_context(bridge, lane, cli, svc, environment, account_id, principal, *, read_summary=True):
    control = lane / "control.json"
    config = _document(control)
    mode = svc["mode"]
    domain = svc["domain"]
    if (mode != config.get("mode") or config.get("principal") != principal or not principal
            or config.get("scope") != f"{domain['venue']}-{domain['instrument']}"
            or any(not svc.get(k) or svc[k] != config.get(k)
                   for k in ("timeline", "token", "control_token", "boot_file"))
            or svc.get("bind") != config.get("control_addr")
            or (environment == "paper") != (mode == "PAPER")):
        raise ValueError("FUNDING_BINDING_INVALID")
    cli.local_addr(svc["bind"])
    operator = mode == "LIVE_CONTROLLED" and principal == "private-operator"
    ctx = dict(bridge=bridge, cli=cli, lane=lane, svc=svc, environment=environment, account_id=account_id,
               principal=principal, operator=operator)

    def verify_endpoint():
        if _document(control) != config or mode == "LIVE" and _document(lane / "service.json") != svc:
            raise ValueError("FUNDING_BINDING_CHANGED")

    def call(request):
        from funding_actions import PRINCIPAL_OPERATIONS
        action = request["action"]
        if not (action in {"STATUS", "RISK_STATUS"}
                or mode != "LIVE" and action == "PREFLIGHT"
                or operator and action == "CONFIRM_PRINCIPAL"
                or ctx["operator"] and principal == "private-operator" and action in {"RISK_SET", "RISK_DISABLE", "RISK_RESUME"}
                or mode == "LIVE" and ctx["operator"] and action == "CONFIRM_PRINCIPAL"
                and request["command"]["action"] in PRINCIPAL_OPERATIONS
                or mode == "PAPER" and action == "ACTIVATE_CONTRACT"):
            raise ValueError("FUNDING_ACTION_DENIED")
        # Recheck the original endpoint before handing the path to native control.
        verify_endpoint()
        with TemporaryDirectory(dir=lane) as temp:
            payload = Path(temp) / "request.json"
            cli.write(payload, request)
            try:
                result = cli.native("myrmeon-control", "--config", str(control), "--action", "capital",
                                    "--principal", principal, "--request", str(payload), timeout=12)
            except subprocess.TimeoutExpired as error:
                raise TimeoutError("FUNDING_CONTROL_TIMEOUT") from error
        if not isinstance(result, dict) or result.get("type") != "CAPITAL_RESULT":
            raise ValueError("FUNDING_REPLY_INVALID")
        return result

    try:
        summary = {"action": "STATUS"}
        if operator and domain.get("product") == "SPOT" and domain.get("instrument"):
            # Use one owner snapshot for the grant, free inventory and financial revision.
            summary["inventory_instrument"] = domain["instrument"]
        status = call(summary) if read_summary else {"status": "BLOCKED"}
        if "inventory_instrument" in summary and "inventory" in status:
            grant = (status.get("capital") or {}).get("grant") or {}
            if status.get("status") != "OK" or grant.get("revoked") is not True:
                status = {key: value for key, value in status.items() if key != "inventory"}
    except (ValueError, OSError):
        # A Paper lane may not have a capital owner. It still has independent
        # approval and recovery checks. Never interpret an error as UNBOUND.
        status = {"status": "BLOCKED"}
    ctx.update(status=status, call=call, verify_endpoint=verify_endpoint, now_ms=_now())
    return ctx


def _registered(ctx, account):
    """Funding requires the current registered account and independent venue verification."""
    svc, lane = ctx["svc"], ctx["lane"]
    ctx["cli"]._desk_source(svc)
    return (account.get("verification") == "LIVE_ACCOUNT_READ_VERIFIED"
            and account.get("credential_ref") == ctx["account_id"]
            and type(account.get("last_verified_at_ns")) is int
            and 0 < account["last_verified_at_ns"] // 1_000_000 <= ctx["now_ms"]
            and type(account.get("registered_revision")) is int
            and account["registered_revision"] == account["revision"]
            and account.get("registered_lane_sha256") == account["approved_lane_sha256"]
            and Path(account["service_config"]) == lane / "service.json"
            and bool(account.get("registered_risk_domain"))
            and account["registered_risk_domain"] == svc["domain"]["risk_domain"]
            and svc["account_policy"]["schema"] == "personal-policy/1")


def _read_only_cash(ctx, view, summary, state, risk, watch, started):
    """A single owner STATUS may attest cash while principal operations remain blocked."""
    read = summary.get("local_read") or {}
    cash = read.get("cash")
    if (not cash or state.get("type") != "STATUS_REPORT" or risk.get("conflict") is not False
            or summary.get("detail") == "SHARED_HISTORY_CONFLICT"
            or view["personal"]["last_sync_at_ms"] is None):
        return
    try:
        binding = _stop_binding(ctx["cli"], ctx["lane"], ctx["svc"])
        if _stop_writer(state, binding) is None:
            return
    except (KeyError, ValueError, OSError, TypeError):
        return
    # read_account_status checks the watch account, epoch, ticket, quote and
    # ledger breakdown. A contradictory resource observation invalidates the read.
    if risk.get("resource") is not None or view["personal"]["product"] == "PREDICTION_CLAIM":
        from funding_view import account_snapshot
        snapshot = account_snapshot(cash["asset"], dict(summary, watch=watch, resource=risk.get("resource"),
                                                        auth_generation=state.get("auth_generation")))
        if snapshot["available"] is None or snapshot["available"] != cash.get("venue_free"):
            return
    if time.monotonic_ns() < started + watch["remaining_ns"] and _now() < read["expires_at_ms"]:
        view.update(asset=cash["asset"], account_available=cash["available"], account_cash=cash,
                    account_available_until_ms=read["expires_at_ms"])


def _personal_context(bridge, cli, account, read_summary, read_view):
    """Only a verified native owner may upgrade the health view to private principal operations."""
    state = account.get("state")
    if state not in {"CONFIGURED", "DELETED", "REVOKED"}:
        raise ValueError("FUNDING_ACCOUNT_UNAVAILABLE")
    info = dict(credential_state=state, service_status="not_enabled", connected=None, sync_ready=None,
                last_sync_at_ms=None, stopped=None, next_step="CHECK_SETTINGS")
    prediction = account.get("venue") == "polymarket" and account.get("product") == "PREDICTION_CLAIM"
    if account.get("product") in {"SPOT", "PERP", "PREDICTION_CLAIM"}:
        info["product"] = account["product"]
    if prediction:
        # A verified observation is never desk authority, even for receipt lookup.
        from funding_view import account_snapshot
        info["account_snapshot"] = account_snapshot("pUSD")
    view = dict(environment="live", account_id=account["account_id"], revision=str(account["revision"]),
                observed_at_ms=_now(), stage="BLOCKED", personal=info, allowed_actions=[],
                blocked_reasons=["LIVE_FUNDING_READ_ONLY"], missing_evidence=[], asset=None,
                manual_free=None, managed_principal=None, allocatable=None, loss=None, in_transit=None,
                books=[], strategies=[], tasks=[])
    fallback = {"personal_view": view}
    if state != "CONFIGURED":
        return fallback
    if account.get("live_enabled") is not True:
        info["next_step"] = "CHECK_BINDING"
        return fallback
    try:
        root = account_workspace(bridge._env("MYRMEON_DESKTOP_CONFIG_ROOT"), bridge.ROOT)
        lane = cli.registered_lane(root, account)
        if lane is None:
            raise ValueError("FUNDING_ACCOUNT_UNAVAILABLE")
        ctx = _owner(bridge, cli, account, lane, False)
    except (KeyError, ValueError, OSError, TypeError, subprocess.SubprocessError) as error:
        incompatible = isinstance(error, ValueError) and str(error).startswith("REINITIALIZE_REQUIRED")
        info.update(service_status="needs_repair", next_step="REINITIALIZE_REQUIRED" if incompatible else "CHECK_BINDING")
        if incompatible and read_view:
            info["database_issue"] = cli.local_database_issue(root, account)
        return fallback
    try:
        registered = _registered(ctx, account)
    except (KeyError, ValueError, TypeError, AttributeError, OSError):
        registered = False
    if not read_summary:
        return ctx if registered else fallback
    if not read_view and not registered:
        return fallback
    svc = ctx["svc"]
    domain = svc["domain"]
    summary = {"account_id": account["account_id"], "ticket_defaults": {"quote": svc.get("quote")}}
    started = time.monotonic_ns()
    reply = read_account_status(cli, lane, svc["execution_risk"].get("account_watch") is True,
                                summary, expected_scope=f"{domain['venue']}-{domain['instrument']}")
    view["observed_at_ms"] = _now()
    info.update(service_status=summary["service_status"], next_step="CHECK_SERVICE")
    if reply is None:
        offline = summary["service_status"] == "offline"
        if offline:
            info["connected"] = False
        if read_view and registered:
            info["database_issue"] = cli.local_database_issue(root, account)
            if not offline and summary.get("detail") not in {"CONTROL_QUERY_TIMEOUT", "CONTROL_QUERY_UNVERIFIED"}:
                return fallback
            try:
                operation = _status(ctx, None, local_only=True)
                if operation:
                    view["operation"] = operation
            except (OSError, KeyError, TypeError, ValueError):
                pass
        return fallback
    synced, state, responsibilities, risk, watch = reply
    control = summary["service_control"]
    stops = (control["stopped"], control["gateway_stopped"])
    stopped = True if any(v is True for v in stops) else False if all(v is False for v in stops) else None
    last = summary["last_sync_at_ns"]
    if type(last) is int and 0 < last // 1_000_000 <= view["observed_at_ms"]:
        info["last_sync_at_ms"] = last // 1_000_000
    info.update(connected=True, sync_ready=synced, stopped=stopped)
    if summary["service_status"] == "available":
        info["next_step"] = "CHECK_ACTIVITY"
    elif summary["service_status"] == "sync_unverified":
        info["next_step"] = "CHECK_SYNC"
    if (not registered or summary["service_status"] != "available" or stopped is not False
            or not synced or info["last_sync_at_ms"] is None):
        if read_view and registered and (stopped or control["recovery_basis"] == "ORDER_RESERVES_RETAINED"):
            _read_only_cash(ctx, view, summary, state, risk, watch, started)
        return fallback
    epoch, writer = control["restore_epoch"], control["writer_instance_id"]
    if (watch.get("account") != account["account_id"] or type(epoch) is not int or epoch < 0
            or state.get("risk_domain") not in (None, domain["risk_domain"]) or risk.get("conflict") is not False
            or type(watch.get("epoch")) is not int or watch["epoch"] != epoch
            or not isinstance(writer, str) or not writer
            or type(watch.get("remaining_ns")) is not int or watch["remaining_ns"] <= 0):
        return fallback
    deadline = started + watch["remaining_ns"]
    if prediction:
        summary.update(watch=watch, resource=risk.get("resource"), coverage=watch.get("coverage"),
                       auth_generation=state.get("auth_generation"),
                       settlement_pending=responsibilities.get("settlement_pending"))
        snapshot = account_snapshot(svc["quote"], summary)
        if time.monotonic_ns() >= deadline or snapshot["observed_at_ms"] is None:
            return fallback
    try:
        status = ctx["call"]({"action": "STATUS"})
        binding = cli._desk_binding(svc, status)
    except (KeyError, ValueError, OSError, TypeError, subprocess.SubprocessError):
        binding = None
    if time.monotonic_ns() >= deadline:
        return fallback
    if prediction:
        info["account_snapshot"] = snapshot
    if binding is None:
        return fallback
    ctx.update(status=status, operator=True, now_ms=_now(), personal=info, fallback=view,
               local_read=summary.get("local_read"), watch_deadline=deadline,
               owner=dict(writer=writer, epoch=epoch, binding=binding))
    return ctx


def _live(bridge, account_id, read_summary, read_view):
    cli = runtime_cli(bridge)
    catalogue = cli.native("myrmeon-control", "credentials", "status", timeout=10)
    matches = [a for a in catalogue["accounts"] if a.get("account_id") == account_id]
    if catalogue.get("ok") is not True or len(matches) != 1:
        raise ValueError("FUNDING_ACCOUNT_UNAVAILABLE")
    account = matches[0]
    mode = account["environment"]
    if mode == "LIVE":
        return _personal_context(bridge, cli, account, read_summary, read_view)
    if mode != "LIVE_CONTROLLED" or account.get("state") != "CONFIGURED":
        raise ValueError("FUNDING_ACCOUNT_UNAVAILABLE")
    # Controlled fixtures have no live approval slot. Only the explicitly
    # configured local service can own them. Never search by display name.
    control = Path(bridge._env("MYRMEON_MCP_CONTROL_CONFIG", ""))
    if control.name != "control.json" or not control.is_absolute() or control.resolve() != control:
        raise ValueError("FUNDING_CONTROL_UNBOUND")
    return _owner(bridge, cli, account, control.parent, read_summary)


def _owner(bridge, cli, account, lane, read_summary):
    account_id, mode = account["account_id"], account["environment"]
    svc = _document(lane / "service.json")
    domain, venue = svc["domain"], svc["venue"]
    if (mode != svc["mode"] or domain["account"] != account_id
            or any(domain[key] != account[key] for key in ("venue", "product"))
            or venue.get("credential_ref") != account_id
            or type(account["revision"]) is not int or venue.get("credential_revision") != account["revision"]
            or not cli.manual_authority(svc)):
        raise ValueError("FUNDING_BINDING_INVALID")
    if mode == "LIVE_CONTROLLED":
        cli._desk_source(svc)
    elif account.get("approved_lane_sha256") != cli._desk_digest(svc):
        raise ValueError("FUNDING_BINDING_CHANGED")
    return make_context(bridge, lane, cli, svc, "live", account_id, "private-operator",
                        read_summary=read_summary and mode == "LIVE_CONTROLLED")


def _resolve(bridge, environment, account_id, *, read_summary=True, read_view=False):
    if any(name in os.environ for name in ("MYRMEON_AGENT_CONTROL", "MYRMEON_MCP_CAPITAL_CAPABILITY_FILE",
                                           "MYRMEON_OPERATOR_ROOT")):
        # Never upgrade a delegated task or a sealed profile to a personal owner.
        raise ValueError("FUNDING_OPERATOR_REQUIRED")
    if environment == "paper":
        import funding_paper
        if not read_summary:
            lane, _, summary, svc = bridge._paper_lane({"lane_id": account_id})
            return make_context(bridge, lane, funding_paper.runtime_cli(bridge), svc, "paper",
                                account_id, summary["principal"], read_summary=False)
        return funding_paper.resolve(bridge, account_id)
    return _live(bridge, account_id, read_summary, read_view)


def _module(action):
    if action in _CAPITAL:
        import funding_actions
        return funding_actions
    if action in _RISK:
        import funding_risk
        return funding_risk
    if action in _PAPER:
        import funding_paper
        return funding_paper
    raise ValueError("FUNDING_ACTION_DENIED")


def _validate(data):
    def string(val, key=None):
        if not isinstance(val, str) or not 0 < len(val) <= 512 or not val.isprintable():
            return False
        return key == "reason" or (val not in {".", ".."} and "/" not in val and "\\" not in val)

    if (not isinstance(data, dict) or not string(data.get("action"))
            or set(data) - _TEXT - _FLAGS - {"allocations", "strategy_ids", "task_limits"}
            or any(not string(data[k], k) and not (
                data["action"] == "authorize" and k in {"max_principal", "expires_at_ms"}
                and type(data[k]) is dict and data[k] == {"mode": "OFF"})
                for k in _TEXT.intersection(data))
            or any(type(data[k]) is not bool for k in _FLAGS.intersection(data))):
        raise ValueError("FUNDING_INPUT_INVALID")
    if "max_cumulative_notional" in data:
        value = data["max_cumulative_notional"]
        if (data["action"] != "authorize" or value == "999999999999999999.99999999"
                or not re.fullmatch(r"(?:0|[1-9][0-9]{0,17})(?:[.][0-9]{1,8})?", value)):
            raise ValueError("FUNDING_INPUT_INVALID")
    if "task_limits" in data:
        limits = data["task_limits"]
        if (data["action"] != "renew" or not isinstance(limits, dict) or not limits
                or any(not string(name) or not string(value) for name, value in limits.items())):
            raise ValueError("FUNDING_INPUT_INVALID")
    for key in ("strategy_ids", "allocations"):
        if key in data and (not isinstance(data[key], list) or not 1 <= len(data[key]) <= 128):
            raise ValueError("FUNDING_INPUT_INVALID")
    if any(not string(v) for v in data.get("strategy_ids", [])):
        raise ValueError("FUNDING_INPUT_INVALID")
    required = {"allocation_id", "strategy_id", "amount"}
    for row in data.get("allocations", []):
        if (not isinstance(row, dict) or set(row) - required - {"allow_additional_principal"}
                or any(not string(row.get(k)) for k in required)
                or type(row.get("allow_additional_principal", False)) is not bool):
            raise ValueError("FUNDING_INPUT_INVALID")
    _module(data["action"])


def _authorize(ctx, data):
    import funding_view
    action = data["action"]
    if ctx["environment"] == "paper":
        if action not in _PAPER:
            raise ValueError("FUNDING_PAPER_ONLY")
    elif (not ctx["operator"] or ctx["svc"]["mode"] == "LIVE" and action not in (_CAPITAL | _OWNER_RISK)
          or action in _PAPER - {"contract_check"}
          or action == "contract_check" and "allocation_id" in data):
        raise ValueError("FUNDING_ACTION_DENIED")
    if action == "exit_position" and ctx["svc"]["mode"] != "LIVE_CONTROLLED":
        raise ValueError("FUNDING_ACTION_DENIED")
    view = funding_view.project(ctx)
    if (action == "authorize" and any(type(data.get(k)) is dict for k in ("max_principal", "expires_at_ms"))
            and view.get("grant_switches_available") is not True):
        raise ValueError("FUNDING_ACTION_DENIED")
    if action == "transfer_position":
        cap = ctx["status"]["capital"]
        grant = cap["grant"]
        if (not cap["source_balance"]["funding_evidence_ready"] or grant["revoked"] or cap["grant_expired"]
                or data["instrument"] not in grant["instruments"]
                or data["strategy_id"] not in grant["principal_source"]["strategies_by_task"].get(data["task_id"], [])
                or "renew" not in view["allowed_actions"]):
            raise ValueError("FUNDING_ACTION_DENIED")
        return
    if action == "split":
        sources = [book for book in view["books"] if book["allocation_id"] == data.get("allocation_id")]
        if len(sources) != 1 or action not in sources[0]["allowed_actions"]:
            raise ValueError("FUNDING_ACTION_DENIED")
        targets = view["grant"]["groups"][sources[0]["task_id"]]["targets"]
        if any(row["strategy_id"] == sources[0]["strategy_id"] or row["strategy_id"] not in targets
               for row in data.get("allocations", [])):
            raise ValueError("FUNDING_ACTION_DENIED")
    if action in _OWNER_RISK:
        if data.get("scope") in {"account", "strategy:desk-tickets"}:
            allowed = action in view["allowed_actions"] and not {"strategy_id", "allocation_id"}.intersection(data)
        else:
            allowed = any(action in book["allowed_actions"] and data.get("strategy_id") == book["strategy_id"]
                          and data.get("allocation_id") == book["allocation_id"] for book in view["books"])
        if not allowed:
            raise ValueError("FUNDING_ACTION_DENIED")
        return
    if action in view["allowed_actions"]:
        return
    if not any(action in book["allowed_actions"]
               and all(key not in data or data[key] == book[key] for key in ("allocation_id", "strategy_id", "task_id"))
               for book in view["books"]):
        raise ValueError("FUNDING_ACTION_DENIED")


def _scope(ctx):
    return dict(environment=ctx["environment"], account_id=ctx["account_id"],
                principal=ctx["principal"], service_sha256=_digest(ctx["svc"]))


def _folder(ctx):
    folder = ctx["lane"] / ".desktop-funding"
    if folder.resolve() != folder:
        raise ValueError("FUNDING_BINDING_INVALID")
    return folder


def _record(path, row):
    # Immutable, exclusive creation survives lost replies and competing bridges.
    # A torn attempt must only permit original-ID lookup.
    payload = json.dumps(row, allow_nan=False, ensure_ascii=False, sort_keys=True).encode()
    if len(payload) > 4 << 20:
        raise ValueError("FUNDING_RECORD_TOO_LARGE")
    with path.open("xb") as stream:
        stream.write(payload)
        stream.flush()
        os.fsync(stream.fileno())


def _expired_rejection(ctx, plan):
    folder = _folder(ctx)
    request = plan["request"]
    found = None
    for path in folder.glob("desk-*.result.json"):
        identity = path.name.split(".")[0]
        if not _ID.fullmatch(identity):
            continue
        try:
            row = _document(path)
            if (row.get("action") != "renew" or row.get("stage") != "REJECTED"
                    or row.get("operation_id") != identity or row.get("message") == "RENEWAL_CONFLICT"):
                continue
            old = _review(ctx, identity)
            prior = old["plan"]["request"]
            if (row["digest"] != _digest(old) or old["owner"]["binding"] != ctx["owner"]["binding"]
                    or prior["command_id"] != identity or prior["action"] != "AUTHORIZE"
                    or prior["grant_id"] != request["grant_id"]
                    or prior["grant_generation"] != request["grant_generation"]
                    or prior["expires_at_ms"] > ctx["now_ms"]):
                continue
            if found is None or prior["expires_at_ms"] > found["expires_at_ms"]:
                found = dict(command_id=identity, expires_at_ms=prior["expires_at_ms"], request=prior)
        except (ValueError, KeyError, OSError, TypeError, AttributeError):
            continue
    return found


def _review_context(ctx, data, identity):
    # The owner exposes the prior replacement digest only for an available
    # command ID. Authorize and build from that same private STATUS snapshot.
    if data["action"] != "renew" or "task_limit" not in data:
        return ctx
    if ctx["svc"]["mode"] != "LIVE_CONTROLLED" or not ctx["operator"] or ctx["principal"] != "private-operator":
        raise ValueError("FUNDING_ACTION_DENIED")
    cap = ctx["status"].get("capital") or {}
    grant = cap.get("grant") or {}
    if cap.get("grant_expired") is not True or grant.get("revoked") is not False:
        raise ValueError("FUNDING_ACTION_DENIED")
    status = ctx["call"](dict(action="STATUS", grant_id=grant["grant_id"],
                              grant_generation=grant["grant_generation"], review_command_id=identity))
    if status.get("available_command_id") != identity or status.get("capital", {}).get("grant") != grant:
        raise ValueError("FUNDING_PLAN_CHANGED")
    return dict(ctx, status=status)


def _preview(ctx, data):
    action = data["action"]
    identity = "desk-" + uuid4().hex
    ctx = _review_context(ctx, data, identity)
    _authorize(ctx, data)
    expires = ctx["now_ms"] + (60_000 if action in {"exit", "exit_position"} else _TTL_MS)
    plan, changes = _module(action).build(ctx, data, identity, expires)
    if plan.get("command_id", plan.get("request", {}).get("command_id")) != identity:
        raise ValueError("FUNDING_COMMAND_MISMATCH")
    expires = min(expires, plan.get("preflight_expires_at_ms", expires))
    if action not in {"revoke", "renew", "exit", "exit_position"}:
        grant = (ctx["status"].get("capital") or {}).get("grant") or {}
        if action in {"allocate", "add", "split", "return", "transfer_position"}:
            if grant["expires_at_ms"] != {"mode": "OFF"}:
                expires = min(expires, grant["expires_at_ms"])
        if "expires_at_ms" in changes and changes["expires_at_ms"] != "OFF":
            expires = min(expires, int(changes["expires_at_ms"]))
    if expires <= _now():
        raise ValueError("FUNDING_PLAN_EXPIRED")
    review = dict(review_id=identity, scope=_scope(ctx), input=data, expires_at_ms=expires,
                  plan=plan, changes=changes)
    if ctx["svc"]["mode"] == "LIVE":
        review["owner"] = ctx["owner"]
    if action == "renew" and plan["operation"] == "RENEW" and ctx["svc"]["mode"] == "LIVE":
        previous = _expired_rejection(ctx, plan)
        if previous:
            review["replace_expired"] = previous
    folder = _folder(ctx)
    folder.mkdir(exist_ok=True, mode=0o700)
    _record(folder / (identity + ".review.json"), review)
    return dict(review_id=identity, digest=_digest(review), expires_at_ms=expires,
                action=action, changes=changes, warnings=[])


def _review(ctx, identity):
    row = _document(_folder(ctx) / (identity + ".review.json"))
    if (row["review_id"] != identity or row["scope"] != _scope(ctx)
            or ctx["svc"]["mode"] == "LIVE" and row["input"]["action"] not in (_CAPITAL | _OWNER_RISK)):
        raise ValueError("FUNDING_REVIEW_MISMATCH")
    return row


def _operation(review, stage, message=None):
    identity = review["review_id"]
    if review.get("plan", {}).get("operation") == "UNCHANGED":
        return dict(operation_id=identity, action=review["input"]["action"], stage=stage, command_ids=[], steps=[])
    result = dict(operation_id=identity, action=review["input"]["action"], stage=stage,
                  command_ids=[identity], steps=[dict(command_id=identity, stage=stage)])
    if isinstance(message, str) and re.fullmatch(r"[A-Z0-9_ =·.-]{1,160}", message):
        result["message"] = message
    return result


def _result(review, reply):
    stage = {"AWAITING_JOURNAL": "PENDING", "BLOCKED": "REJECTED"}.get(reply.get("status"), reply.get("status"))
    if stage not in {"DURABLE", "PENDING", "REJECTED", "UNKNOWN", "STALE", "PARTIAL"}:
        return _operation(review, "UNKNOWN")
    if review["input"]["action"] in _PAPER:
        return _operation(review, stage, reply.get("message"))
    if stage in {"DURABLE", "PENDING"}:
        receipt = reply.get("receipt")
        if (not isinstance(receipt, dict)
                or receipt.get("command_id", reply.get("command_id")) != review["review_id"]
                or reply.get("command_id", review["review_id"]) != review["review_id"]):
            return _operation(review, "UNKNOWN")
    return _operation(review, stage, reply.get("code"))


def _lookup(ctx, review):
    plan = review["plan"]
    action = review["input"]["action"]
    if ctx["environment"] == "paper" and "paper_status" not in ctx:
        # Read a fresh Paper snapshot only for a genuinely unresolved command.
        ctx = _resolve(ctx["bridge"], "paper", ctx["account_id"])
        if _scope(ctx) != review["scope"]:
            raise ValueError("FUNDING_BINDING_CHANGED")
    if action in _OWNER_RISK and ctx["svc"]["mode"] == "LIVE":
        binding = ctx["cli"]._desk_binding(ctx["svc"], ctx["call"]({"action": "STATUS"}))
        if binding != review["owner"]["binding"]:
            return {"status": "UNKNOWN"}
        ctx = dict(ctx, operator=True)
    if action in _PAPER or action in _RISK:
        return _module(action).status(ctx, plan)
    request = plan["request"]
    # STATUS checks the complete command with its original generation. A later
    # grant balance or a process exit never establishes this command's result.
    reply = ctx["call"](dict(action="STATUS", grant_id=request["grant_id"],
                             grant_generation=request["grant_generation"], desktop_commands=[request]))
    if (ctx["svc"]["mode"] == "LIVE"
            and ctx["cli"]._desk_binding(ctx["svc"], reply) != review["owner"]["binding"]):
        return {"status": "UNKNOWN"}
    if reply["status"] == "OK" and isinstance(reply.get("receipts"), list) and len(reply["receipts"]) == 1:
        receipt = reply["receipts"][0]
        if plan.get("operation") == "EXTEND_GRANT":
            return _module(action).extension_reply(ctx["cli"], request, receipt)
        return receipt
    return {"status": "UNKNOWN"}


def _status(ctx, identity, *, local_only=False):
    folder = _folder(ctx)
    if identity is None:
        last = max((p for p in folder.glob("desk-*.attempt.json")
                    if _ID.fullmatch(p.name.split(".")[0]) and not p.is_symlink()),
                   key=lambda p: p.stat().st_mtime_ns, default=None)
        if last is None:
            return None
        identity = last.name.split(".")[0]
    attempt = folder / (identity + ".attempt.json")
    if not attempt.exists():
        return None
    review = _review(ctx, identity)
    saved = _operation(review, "UNKNOWN")
    try:
        gate = _document(attempt)
        if gate["digest"] != _digest(review):
            return saved
        if gate.get("not_sent") is True and review["input"]["action"] == "transfer_position":
            return _operation(review, "REJECTED", "TRANSFER_NOT_SENT")
        path = folder / (identity + ".result.json")
        if path.exists():
            row = _document(path)
            if (row["digest"] == _digest(review)
                    and row["stage"] in {"UNKNOWN", "PENDING", "PARTIAL", "REJECTED", "DURABLE", "STALE"}):
                saved = _operation(review, row["stage"], row.get("message"))
                track_worker = (review["input"]["action"] in {"paper_activate", "paper_once"}
                                and review["plan"].get("command"))
                if row["stage"] in {"REJECTED", "STALE"} or row["stage"] == "DURABLE" and not track_worker:
                    return saved
    except (OSError, KeyError, TypeError, ValueError):
        pass  # A torn local file cannot supersede native receipts.
    if local_only:
        return saved
    try:
        operation = _result(review, _lookup(ctx, review))
        return saved if operation["stage"] == "UNKNOWN" else operation
    except Exception:
        return saved


def _confirm(ctx, identity, digest):
    review = _review(ctx, identity)
    if digest != _digest(review):
        raise ValueError("FUNDING_REVIEW_MISMATCH")
    folder = _folder(ctx)
    attempt = folder / (identity + ".attempt.json")
    if attempt.exists():
        return _status(ctx, identity)
    expires = review["expires_at_ms"]
    data = review["input"]
    action = data["action"]
    if _now() >= expires or ctx.get("owner") != review.get("owner"):
        return _operation(review, "STALE")
    module = _module(action)
    try:
        ctx = _review_context(ctx, data, identity)
        _authorize(ctx, data)
        if action in _PAPER:
            module.revalidate(ctx, review["plan"])
        else:
            plan, changes = module.build(ctx, data, identity, expires)
            if _digest([plan, changes]) != _digest([review["plan"], review["changes"]]):
                return _operation(review, "STALE")
    except (KeyError, ValueError, TypeError):
        return _operation(review, "STALE")
    if (_now() >= expires or digest != _digest(review)
            or ctx["svc"]["mode"] == "LIVE" and time.monotonic_ns() >= ctx["watch_deadline"]):
        return _operation(review, "STALE")
    if review["plan"].get("operation") == "UNCHANGED":
        return _operation(review, "UNCHANGED")
    try:
        _record(attempt, {"digest": digest})
    except FileExistsError:
        return _status(ctx, identity)
    try:
        if action == "renew" and "replace_expired" in review:
            ctx = dict(ctx, replace_expired=review["replace_expired"])
        result = (_operation(review, "STALE") if _now() >= expires
                  else _result(review, module.submit(ctx, review["plan"])))
    except Exception as exc:
        if action == "transfer_position":
            if isinstance(exc, ValueError) and str(exc) in {"FUNDING_ACTION_DENIED", "FUNDING_PLAN_CHANGED", "FUNDING_BINDING_CHANGED"}:
                result = _operation(review, "REJECTED", "TRANSFER_NOT_SENT")
            else:
                result = _operation(review, "UNKNOWN", "TRANSFER_UNVERIFIED")
        elif action != "renew":
            return _operation(review, "UNKNOWN")
        elif isinstance(exc, ValueError) and re.fullmatch(
                r"(?:[^\n]*: )?CAPITAL_(?:REPLACEMENT|EXTENSION)_REVIEW_STALE", str(exc)):
            result = _operation(review, "STALE")
        elif isinstance(exc, ValueError) and re.fullmatch(r"(?:[^\n]*: )?CAPITAL_OPERATOR_REVIEW_ID_CONFLICT", str(exc)):
            result = _operation(review, "REJECTED", "RENEWAL_CONFLICT")
        else:
            reason = "RENEWAL_TIMEOUT" if isinstance(exc, (TimeoutError, subprocess.TimeoutExpired)) else "RENEWAL_UNVERIFIED"
            result = _operation(review, "UNKNOWN", reason)
    try:
        _record(folder / (identity + ".result.json"), dict(digest=digest, **result))
    except OSError:
        pass  # The attempt is already pinned. Future queries use native STATUS.
    return result


def dispatch(bridge, method, params):
    """The only renderer boundary. Never propagate CLI stderr, paths or private plans."""
    try:
        allowed = {"funding_view": {"operation_id"} if params.get("environment") == "paper" else set(), "funding_preview": {"input"},
                   "funding_confirm": {"review_id", "digest"}, "funding_status": {"operation_id"}}
        environment, account = params.get("environment"), params.get("account_id")
        if (set(params) - {"environment", "account_id"} - allowed[method]
                or environment not in ("live", "paper") or not isinstance(account, str)
                or not re.fullmatch(r"[a-z0-9_-]{1,64}" if environment == "live"
                                    else r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}", account)):
            raise ValueError("FUNDING_INPUT_INVALID")
        if method == "funding_preview":
            _validate(params.get("input"))
        if method == "funding_confirm" and (
                not isinstance(params.get("review_id"), str) or not _ID.fullmatch(params["review_id"])
                or not isinstance(params.get("digest"), str) or not _DIGEST.fullmatch(params["digest"])):
            raise ValueError("FUNDING_INPUT_INVALID")
        identity = params.get("operation_id")
        if "operation_id" in params and (not isinstance(identity, str) or not _ID.fullmatch(identity)):
            raise ValueError("FUNDING_INPUT_INVALID")
        ctx = _resolve(bridge, environment, account, read_summary=method != "funding_status",
                       read_view=method == "funding_view")
        if "personal_view" in ctx:
            if method == "funding_view":
                return ctx["personal_view"]
            if method == "funding_status":
                return None
            raise ValueError("FUNDING_ACTION_DENIED")
        if method == "funding_view":
            import funding_view
            view = funding_view.project(ctx)
            if environment == "paper":
                # One request-scoped, verified Paper context supplies both projections.
                # _review checks the persisted scope before _lookup uses paper_status.
                try:
                    receipt = _status(ctx, identity)
                except (OSError, ValueError, TypeError, KeyError):
                    if identity:
                        raise ValueError("FUNDING_RECEIPT_UNVERIFIED") from None
                    # An unreadable previous review must not hide independently verified
                    # balances or allow the operator to act on an unverified scope.
                    view.update(stage="STALE", allowed_actions=[])
                    for book in view["books"]:
                        book["allowed_actions"] = []
                    view["blocked_reasons"].append("UNVERIFIED_SCOPE")
                    return view
                if identity and receipt is None:
                    raise ValueError("FUNDING_RECEIPT_UNVERIFIED")
                if receipt is not None:
                    view["operation"] = receipt
            return view
        if method == "funding_preview":
            return _preview(ctx, params["input"])
        if method == "funding_confirm":
            return _confirm(ctx, params["review_id"], params["digest"])
        return _status(ctx, identity)
    except Exception as error:
        code = getattr(error, "code", None) or (str(error) if isinstance(error, ValueError) else "")
        if not isinstance(code, str) or not re.fullmatch(r"(?:FUNDING|RISK|PAPER|CONTRACT|LANE)_[A-Z0-9_]{1,54}", code):
            code = "FUNDING_UNAVAILABLE"
        raise bridge.BridgeFault(code) from None
