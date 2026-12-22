"""Reviewed private-operator loss protection for account, Manual and strategy books."""
import re

_SCALE = 100_000_000


def _uint(value, maximum):
    if not isinstance(value, str) or not re.fullmatch(r"[0-9]{1,19}", value) or int(value) > maximum:
        raise ValueError("FUNDING_INTEGER_INVALID")
    return int(value)


def _units(value):
    if not isinstance(value, str) or not re.fullmatch(r"-?[0-9]{1,31}(?:\.[0-9]{1,8})?", value):
        raise ValueError("FUNDING_AMOUNT_INVALID")
    whole, _, fraction = value.lstrip("-").partition(".")
    raw = int(whole) * _SCALE + int(fraction.ljust(8, "0"))
    if raw >= 2**127:
        raise ValueError("FUNDING_AMOUNT_INVALID")
    return -raw if value.startswith("-") else raw


_ACTIONS = {"risk_set", "risk_disable", "risk_resume"}
_OWNER_SCOPES = {"account", "strategy:desk-tickets"}


def _target(ctx, params):
    scope = params.get("scope")
    source = ctx["cli"]._desk_source(ctx["svc"])
    if source["account"] != ctx["account_id"]:
        raise ValueError("FUNDING_TARGET_INVALID")
    if scope in _OWNER_SCOPES:
        if {"strategy_id", "allocation_id"}.intersection(params):
            raise ValueError("RISK_SCOPE_INVALID")
        return scope, {}, {}
    strategy = params["strategy_id"]
    if strategy == "desk-tickets" or scope not in (None, "strategy:" + strategy):
        raise ValueError("RISK_SCOPE_INVALID")
    cli, svc, status = ctx["cli"], ctx["svc"], ctx["status"]
    capital = status["capital"]
    binding = cli._desk_binding(svc, status)
    grant = cli._confirmed_desk_grant(status, binding, exit_at_ms=ctx["now_ms"] if capital["grant"]["revoked"] else None)
    cli._desk_check_terms(svc, source, grant)
    books = [book for book in capital["allocations"] if book["allocation_id"] == params["allocation_id"]
             and book["strategy_id"] == strategy]
    if (capital["pending"] is not None or len(books) != 1
            or strategy not in grant["principal_source"]["strategies_by_task"][books[0]["task_id"]]):
        raise ValueError("FUNDING_TARGET_INVALID")
    fields = {}
    if svc["mode"] == "LIVE":
        revision = capital["source_balance"]["financial_revision"]
        if type(revision) is not int or revision < 0 or revision != books[0]["financial_revision"]:
            raise ValueError("FUNDING_EVIDENCE_INCOMPLETE")
        fields.update(grant_id=grant["grant_id"], grant_generation=grant["grant_generation"], financial_revision=revision)
    return "strategy:" + strategy, fields, dict(strategy_id=strategy, allocation_id=params["allocation_id"])


def build(ctx, params, command_id, expires_at_ms):
    try:
        action = params["action"]
        if action == "risk_select":
            raise ValueError("RISK_DELEGATION_REQUIRED")
        if action not in _ACTIONS:
            raise ValueError("FUNDING_ACTION_INVALID")
        if (ctx["environment"] != "live" or ctx.get("operator") is not True
                or ctx["principal"] != "private-operator" or ctx["svc"]["mode"] not in ("LIVE", "LIVE_CONTROLLED")):
            raise ValueError("RISK_OPERATOR_REQUIRED")
        keys = {"action", "strategy_id", "allocation_id", "scope", "reason"}
        if action != "risk_resume":
            keys.add("metric")
        if action == "risk_set":
            keys.add("value")
        if set(params) - keys:
            raise ValueError("RISK_SCOPE_INVALID")
        reason = params["reason"]
        if not isinstance(reason, str) or not reason.strip() or len(reason.encode()) > 512:
            raise ValueError("RISK_REASON_REQUIRED")
        scope, fields, changes = _target(ctx, params)
        request = dict(action=action.upper(), command_id=command_id, scope=scope, reason=reason, **fields)
        changes.update(scope=scope, reason=reason, **{k: str(v) for k, v in fields.items()})
        query = dict(action="RISK_STATUS", scope=scope)
        if action != "risk_resume":
            metric = params["metric"]
            if metric not in ("daily_loss", "drawdown_bps"):
                raise ValueError("RISK_METRIC_INVALID")
            request["metric"] = changes["metric"] = metric
        if action == "risk_set":
            value = params["value"]
            daily = metric == "daily_loss"
            limit = _units(value) if daily else _uint(value, 10000)
            if limit <= 0:
                raise ValueError("RISK_LIMIT_INVALID")
            query["initial_limit"] = dict(metric=metric, value=value)
            request["value"] = changes["value"] = value
        row = ctx["call"](query)
        revision = row.get("revision")
        if (row.get("status") != "OK" or row.get("scope") != scope or type(revision) is not int or revision < 0
                or type(row.get("account_restricted")) is not bool or type(row.get("account_loss_latched")) is not bool):
            raise ValueError("RISK_STATUS_UNAVAILABLE")
        policy = row["policy"]
        if policy is None:
            if revision or action != "risk_set":
                raise ValueError("RISK_STATUS_UNAVAILABLE")
        elif (policy.get("durable") is not True or policy.get("valuation_fresh") is not True
              or type(policy.get("restricted")) is not bool or type(policy.get("loss_latched")) is not bool):
            raise ValueError("RISK_LOCKED_OR_STALE")
        request["expected_revision"] = revision
        changes["revision"] = str(revision)
        if action == "risk_resume":
            if not policy["loss_latched"]:
                raise ValueError("RISK_NO_CHANGE")
            changes["before"] = "LATCHED"
        else:
            before = policy["state"].get(metric) if policy else None
            changes["before"] = str(before) if before is not None else "UNSET"
            if action == "risk_disable" and before is None:
                raise ValueError("RISK_NO_CHANGE")
            if action == "risk_set":
                if before is not None and limit == (_units(before) if daily else _uint(str(before), 10000)):
                    raise ValueError("RISK_NO_CHANGE")
                trigger = row.get("initial_trigger")
                if policy:
                    valuation = policy["valuation"]
                    actual = _units(valuation["net_daily_loss"]) if daily else _uint(str(valuation["drawdown_bps"]), 10000)
                    trigger = actual >= limit
                changes["immediate_trigger"] = ("YES" if trigger else "NO") if type(trigger) is bool else "UNKNOWN"
        return {"request": request}, changes
    except (KeyError, TypeError, AttributeError) as error:
        raise ValueError("FUNDING_EVIDENCE_INCOMPLETE") from error


def submit(ctx, plan):
    request = plan["request"]
    if request["action"].lower() not in _ACTIONS:
        raise ValueError("FUNDING_ACTION_INVALID")
    if ctx.get("operator") is not True or ctx.get("principal") != "private-operator":
        raise ValueError("RISK_OPERATOR_REQUIRED")
    return ctx["call"](request)


def status(ctx, plan):
    request = plan["request"]
    if (ctx.get("operator") is not True or ctx.get("principal") != "private-operator"
            or request["action"].lower() not in _ACTIONS):
        raise ValueError("RISK_OPERATOR_REQUIRED")
    row = ctx["call"](dict(action="RISK_STATUS", scope=request["scope"], reviewed_command=request))
    # Older services return an ordinary policy snapshot. Never infer an
    # acknowledgment from that snapshot, even if the threshold matches.
    if (row.get("command_id") != request["command_id"]
            or row.get("status") not in ("DURABLE", "AWAITING_JOURNAL")
            or type((row.get("receipt") or {}).get("sequence")) is not int):
        return dict(status="UNKNOWN", command_id=request["command_id"])
    return row
