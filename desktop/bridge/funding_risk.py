"""Reviewed desktop profit actions and operator-only strategy protection."""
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


def _cash(raw):
    return f"{raw // _SCALE}.{raw % _SCALE:08d}".rstrip("0").rstrip(".")


def _risk(ctx, params, command_id, book):
    scope = "strategy:" + book["strategy_id"]
    if (set(params) - {"action", "strategy_id", "allocation_id", "scope", "metric", "value", "reason"}
            or params.get("scope", scope) != scope or params.get("strategy_id") != book["strategy_id"]):
        raise ValueError("RISK_SCOPE_INVALID")
    metric, reason, value = params["metric"], params["reason"], params["value"]
    if not isinstance(reason, str) or not reason.strip() or len(reason.encode()) > 512:
        raise ValueError("RISK_REASON_REQUIRED")
    if metric not in ("daily_loss", "drawdown_bps"):
        raise ValueError("RISK_METRIC_INVALID")
    daily = metric == "daily_loss"
    limit = _units(value) if daily else _uint(value, 10_000)
    if limit <= 0:
        raise ValueError("RISK_LIMIT_INVALID")
    row = ctx["call"](dict(action="RISK_STATUS", scope=scope,
                           initial_limit=dict(metric=metric, value=value)))
    if (row.get("status") != "OK" or row.get("scope") != scope or row.get("account_restricted") is not False
            or row.get("account_loss_latched") is not False or type(row.get("revision")) is not int
            or row["revision"] < 0):
        raise ValueError("RISK_STATUS_UNAVAILABLE")
    policy = row["policy"]
    before, trigger = None, "UNKNOWN"
    if policy is None:
        if row["revision"]:
            raise ValueError("RISK_STATUS_UNAVAILABLE")
        # Older services and unavailable valuations do not prove a safe first limit.
        initial = row.get("initial_trigger")
        if type(initial) is bool:
            trigger = "YES" if initial else "NO"
    else:
        if (policy.get("durable") is not True or policy.get("restricted") is not False
                or policy.get("loss_latched") is not False or policy.get("valuation_fresh") is not True):
            raise ValueError("RISK_LOCKED_OR_STALE")
        before = policy["state"].get(metric)
        if before is not None:
            old = _units(before) if daily else _uint(str(before), 10_000)
            if limit >= old:
                raise ValueError("RISK_NO_CHANGE" if limit == old else "RISK_RELAXATION_REFUSED")
        reading = policy["valuation"]
        actual = _units(reading["net_daily_loss"]) if daily else _uint(str(reading["drawdown_bps"]), 10_000)
        trigger = "YES" if actual >= limit else "NO"
    request = dict(action="RISK_SET", scope=scope, command_id=command_id, reason=reason,
                   metric=metric, value=value, expected_revision=row["revision"])
    changes = dict(metric=metric, before="UNSET" if before is None else str(before),
                   value=value, reason=reason, revision=str(row["revision"]), immediate_trigger=trigger)
    return {"request": request}, changes


def _profit(ctx, params, command_id, book, grant):
    setting = params["action"] == "profit_policy"
    fields = {"action", "allocation_id", "strategy_id"}
    if setting:
        fields.update(("reinvest_bps", "period_ms"))
    if set(params) - fields or params.get("allocation_id") != book["allocation_id"]:
        raise ValueError("PROFIT_FIELDS_INVALID")
    maximum = grant.get("max_reinvest_bps")
    if type(maximum) is not int or not 0 <= maximum <= 10_000:
        raise ValueError("PROFIT_LIMIT_UNKNOWN")
    policy = book.get("profit_policy")
    previous = policy["reinvest_bps"] if policy is not None else None
    bps = _uint(params["reinvest_bps"], 10_000) if setting else previous
    if type(bps) is not int or not 0 <= bps <= maximum:
        raise ValueError("PROFIT_POLICY_REQUIRED" if bps is None else "PROFIT_LIMIT_EXCEEDED")
    request = dict(action="SET_PROFIT_POLICY" if setting else "SETTLE_PROFIT",
                   command_id=command_id, allocation_id=book["allocation_id"],
                   grant_id=grant["grant_id"], grant_generation=grant["grant_generation"])
    changes = dict(max_reinvest_bps=str(maximum), reinvest_bps=str(bps),
                   before_reinvest_bps="UNSET" if previous is None else str(previous))
    if setting:
        request["reinvest_bps"] = bps
        if "period_ms" in params:
            period = _uint(params["period_ms"], 2**63 - 1 - ctx["now_ms"])
            if period == 0:
                raise ValueError("PROFIT_PERIOD_INVALID")
            request["period_ms"] = period
        changes["period_ms"] = str(request.get("period_ms", "MANUAL"))
    else:
        if book.get("net_realized_profit") is None or book.get("net_realized_unavailable_reason"):
            raise ValueError("PROFIT_EVIDENCE_REQUIRED")
        net = _units(book["net_realized_profit"])
        high = _units(book["profit_high_water"])
        increment = net - high
        if increment * bps >= 2**127:
            raise ValueError("PROFIT_OVERFLOW")
        if increment <= 0:
            raise ValueError("PROFIT_NO_INCREMENT")
        if high < 0 or increment > _units(book["free_cash"]):
            raise ValueError("PROFIT_EVIDENCE_REQUIRED")
        # Native Cash::fee_floor truncates once, to a whole cash unit.
        reinvested = increment * bps // 10_000
        changes.update(net_realized_profit=_cash(net), profit_high_water=_cash(high),
                       increment=_cash(increment), reinvested=_cash(reinvested),
                       retained=_cash(increment - reinvested))
    return dict(request=request, review_sha256=_desk_review(ctx, book, request)), changes


def _desk_review(ctx, book, request):
    """Mirror the native principal_review challenge without persisting service terms."""
    cli, svc, status = ctx["cli"], ctx["svc"], ctx["status"]
    capital = status["capital"]
    binding = cli._desk_digest(svc)
    grant = capital["grant"]
    source = cli._desk_source(svc)
    balance = capital["source_balance"]
    if (balance["funding_evidence_ready"] is not True or balance.get("exit_evidence_ready", False) is not False
            or balance["book"] != source["book"] or balance["asset"] != source["settlement_asset"]
            or type(balance["financial_revision"]) is not int
            or book["financial_revision"] != balance["financial_revision"]
            or _units(capital["pending_return_principal"]) != 0):
        raise ValueError("PROFIT_EVIDENCE_REQUIRED")
    task = book["task_id"]
    return cli._desk_digest(dict(operation=request["action"], principal=grant["principal"],
        service_sha256=binding, credential_revision=svc["venue"]["credential_revision"],
        task_id=task, strategy_id=book["strategy_id"], grant=grant, source_balance=balance,
        allocation=book, remaining_principal=capital["remaining_principal"],
        task_remaining=capital["task_remaining"][task], task_committed=capital["task_committed"].get(task),
        request=request))


def build(ctx, params, command_id, expires_at_ms):
    try:
        if params["action"] == "risk_select":
            raise ValueError("RISK_DELEGATION_REQUIRED")
        cli, svc = ctx["cli"], ctx["svc"]
        if (ctx["environment"] != "live" or ctx.get("operator") is not True
                or ctx["principal"] != "private-operator"):
            raise ValueError("RISK_OPERATOR_REQUIRED")
        source = cli._desk_source(svc)
        if source["account"] != ctx["account_id"]:
            raise ValueError("FUNDING_TARGET_INVALID")
        status_row = ctx["status"]
        capital = status_row["capital"]
        grant = cli._confirmed_desk_grant(status_row, cli._desk_digest(svc))
        cli._desk_check_terms(svc, source, grant)
        if (status_row["status"] != "OK" or capital["projection"] != "DURABLE"
                or capital["pending"] is not None or grant["revoked"] is not False
                or not ctx["now_ms"] < min(expires_at_ms, grant["expires_at_ms"])):
            raise ValueError("FUNDING_GRANT_UNAVAILABLE")
        matches = [row for row in capital["allocations"]
                   if all(key not in params or params[key] == row[key] for key in ("strategy_id", "allocation_id"))]
        if len(matches) != 1 or matches[0]["strategy_id"] == "desk-tickets":
            raise ValueError("FUNDING_TARGET_INVALID")
        book = matches[0]
        if book["strategy_id"] not in grant["principal_source"]["strategies_by_task"][book["task_id"]]:
            raise ValueError("FUNDING_TARGET_INVALID")
        if params["action"] == "risk_set":
            plan, changes = _risk(ctx, params, command_id, book)
        elif params["action"] in ("profit_policy", "settle"):
            plan, changes = _profit(ctx, params, command_id, book, grant)
        else:
            raise ValueError("FUNDING_ACTION_INVALID")
        changes.update(asset=source["settlement_asset"], fee="0", strategy_id=book["strategy_id"], allocation_id=book["allocation_id"])
        return plan, changes
    except (KeyError, TypeError, AttributeError) as error:
        raise ValueError("FUNDING_EVIDENCE_INCOMPLETE") from error


def submit(ctx, plan):
    request = plan["request"]
    if request["action"] == "RISK_SET":
        if ctx.get("operator") is not True:
            raise ValueError("RISK_OPERATOR_REQUIRED")
    elif request["action"] in ("SET_PROFIT_POLICY", "SETTLE_PROFIT"):
        request = dict(action="CONFIRM_PRINCIPAL", command=request, review_sha256=plan["review_sha256"])
    else:
        raise ValueError("FUNDING_ACTION_INVALID")
    return ctx["call"](request)


def status(ctx, plan):
    request = plan["request"]
    if (ctx.get("operator") is not True or ctx.get("principal") != "private-operator"
            or request["action"] != "RISK_SET"):
        raise ValueError("RISK_OPERATOR_REQUIRED")
    row = ctx["call"](dict(action="RISK_STATUS", scope=request["scope"], reviewed_command=request))
    # Older services return an ordinary policy snapshot. Never infer an
    # acknowledgment from that snapshot, even if the threshold matches.
    if (row.get("command_id") != request["command_id"]
            or row.get("status") not in ("DURABLE", "AWAITING_JOURNAL")
            or type((row.get("receipt") or {}).get("sequence")) is not int):
        return dict(status="UNKNOWN", command_id=request["command_id"])
    return row
