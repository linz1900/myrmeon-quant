"""Reviewed principal transfers. Preview uses only the supplied native snapshot."""
import json
import re
import time


PRINCIPAL_OPERATIONS = frozenset({"ALLOCATE", "ADD_PRINCIPAL", "RETURN_PRINCIPAL", "SPLIT", "TRANSFER_POSITION"})
_DRAW = {"allocate": "ALLOCATE", "add": "ADD_PRINCIPAL", "return": "RETURN_PRINCIPAL"}
_FIELDS = {
    "authorize": {"grant_id", "max_principal", "task_id", "task_limit", "strategy_ids",
                  "allow_additional_principal", "expires_at_ms"},
    "renew": {"expires_at_ms"},
    "revoke": set(),
    "allocate": {"allocation_id", "task_id", "strategy_id", "amount", "allow_additional_principal"},
    "split": {"allocation_id", "allocations"},
    "transfer_position": {"task_id", "allocation_id", "strategy_id", "asset", "instrument", "sources", "financial_revision"},
    "add": {"allocation_id", "amount"},
    "return": {"allocation_id", "amount"},
    "exit": {"allocation_id", "amount"},
}


def _integer(text):
    if not isinstance(text, str) or not re.fullmatch(r"0|[1-9][0-9]{0,18}", text):
        raise ValueError("FUNDING_INPUT_INVALID")
    return int(text)


def _text(value):
    return format(value, "f") if value else "0"


def _terms(cli, plan, status, now):
    request = plan["request"]
    previous = status.get("capital", {}).get("grant")
    revoke = plan["operation"] == "REVOKE"
    terms = previous if revoke else request
    source = terms["principal_source"]
    changes = dict(grant_id=request["grant_id"], grant_generation=str(request["grant_generation"]),
                   expires_at_ms=str(terms["expires_at_ms"]), max_principal=terms["principal_limit"],
                   revoked=str(revoke).lower(),
                   instruments=", ".join(terms["instruments"]), rotations=", ".join(source["rotation_tasks"]),
                   asset=source["settlement_asset"], fee="0", amount="0")
    for name, rows in (("task_limits", terms["task_limits"]), ("strategies", source["strategies_by_task"])):
        changes[name] = json.dumps(rows, sort_keys=True, ensure_ascii=False)
    if previous:
        changes["previous_expires_at_ms"] = str(previous["expires_at_ms"])
        capital = status["capital"]
        if plan["operation"] == "RENEW":
            changes["previous_max_principal"] = previous["principal_limit"]
            changes["committed"] = capital["allocated_principal"]
            changes["financial_revision"] = str(capital["source_balance"]["financial_revision"])
            changes["group_budgets"] = json.dumps({
                task: dict(previous_max_principal=old["max_principal"],
                           max_principal=terms["task_limits"][task]["max_principal"],
                           committed=capital["task_committed"].get(task, "0"))
                for task, old in previous["task_limits"].items()
            }, sort_keys=True, ensure_ascii=False)
        by_id = {row["allocation_id"]: row for row in capital["allocations"]}
        affected = {row["strategy_id"] for row in status["workers"]}
        affected.update(contract["strategy_id"] for contract in capital["contracts"]
                        if cli.desk_contract_bound(by_id[contract["allocation_id"]], contract, now))
        changes["affected_strategies"] = ", ".join(sorted(affected))
    return changes


def _authorization(cli, svc, status, action, args, command_id, now):
    if action == "revoke":
        binding = cli._desk_binding(svc, status)
        grant = cli._confirmed_desk_grant(status, binding)
        cli._desk_check_terms(svc, cli._desk_source(svc), grant)
        request = dict(action="REVOKE", command_id=cli._desk_label(command_id),
                       grant_id=grant["grant_id"], grant_generation=grant["grant_generation"])
        plan = dict(operation="REVOKE", principal=grant["principal"], service_sha256=cli._desk_digest(svc),
                    credential_revision=svc["venue"]["credential_revision"], request=request)
        if svc["mode"] == "LIVE":
            plan["desk_binding"] = binding
        return dict(plan, review_sha256=cli._desk_digest(plan))

    terms = None
    if action == "authorize":
        task = dict(strategies=args["strategy_ids"], max_principal=args["task_limit"],
                    allow_rotation=args.get("allow_rotation", False),
                    allow_additional_principal=args["allow_additional_principal"])
        terms = dict(grant_id=args["grant_id"], principal_limit=args["max_principal"],
                     instruments=[args.get("instrument", svc["domain"]["instrument"])], tasks={args["task_id"]: task})
    extra = {}
    if action == "renew" and ("task_id" in args or "strategy_id" in args):
        extra["takeover"] = (args["task_id"], args["strategy_id"])
    return cli.desk_authorization_plan(svc, status, **extra, command_id=command_id, now_ms=now, terms=terms,
                                       limit=args.get("max_principal") if action == "renew" else None,
                                       task_limits=args.get("task_limits"), expires_at_ms=_integer(args["expires_at_ms"]))


def _posting_changes(cli, plan, capital):
    cash = cli.decimal_cash
    request, book = plan["request"], plan["allocation"]
    task, source, grant = plan["task_id"], plan["source_balance"], plan["grant"]
    free, remaining = cash(source["free"]), cash(plan["remaining_principal"])
    task_remaining = cash(plan["task_remaining"])
    managed = cash(book["managed_principal"]) if book else cash("0")
    changes = dict(task_id=task, strategy_id=plan["strategy_id"], grant_id=grant["grant_id"],
                   allocation_id=book["allocation_id"] if book else request["allocation_id"],
                   asset=source["asset"], fee="0", manual_before=_text(free),
                   grant_before=_text(remaining), task_before=_text(task_remaining),
                   managed_before=_text(managed), loss=book["revolving"]["principal_loss"] if book else "0",
                   surplus=book["surplus"] if book else "0")
    limits = {"cash": cash(book["free_cash"])} if book else {}
    if plan["operation"] == "SPLIT":
        principal = cash(plan["principal_amount"])
        amount = principal + cash(plan["other_cash"])
        changes.update(principal_amount=plan["principal_amount"], other_cash=plan["other_cash"])
        for index, row in enumerate(request["allocations"], 1):
            key = f"target_{index}"
            changes[key] = row["strategy_id"]
            changes[key + "_amount"] = row["amount"]
            changes[key + "_add"] = str(row["allow_additional_principal"]).lower()
        managed -= principal
    elif plan["operation"] in ("RETURN_PRINCIPAL", "EXIT_PRINCIPAL"):
        principal = cash(request["amount"])
        amount = principal + cash(request["other_cash"])
        free += amount
        managed -= principal
        changes.update(principal_amount=request["amount"], other_cash=request["other_cash"])
        # Only a durable return releases a commitment. An inactive grant cannot fund a new draw.
        if plan["operation"] == "EXIT_PRINCIPAL":
            changes["grant_before"] = changes["task_before"] = "0"
            remaining = task_remaining = cash("0")
        else:
            remaining = max(0, cash(grant["principal_limit"]) - cash(capital["allocated_principal"]) + principal)
            task_remaining = max(0, cash(grant["task_limits"][task]["max_principal"])
                                 - cash(plan["task_committed"]) + principal)
    else:
        limits = {"manual": free, "grant": remaining, "task": task_remaining}
        if "funding_limit" in source and cash(source["funding_limit"]) < free:
            limits["funding_limit"] = cash(source["funding_limit"])
        amount = cash(request["amount"])
        free -= amount
        remaining -= amount
        task_remaining -= amount
        managed += amount
        changes["allow_additional_principal"] = str((book or request)["allow_additional_principal"]).lower()
    maximum = min(limits.values())
    changes.update(amount=_text(amount), managed_after=_text(managed), manual_after=_text(free),
                   task_after=_text(task_remaining), grant_after=_text(remaining), maximum=_text(maximum),
                   limited_by=", ".join(key for key, value in limits.items() if value == maximum))
    return changes


def _desk(ctx):
    cli, svc = ctx["cli"], ctx["svc"]
    if (ctx["environment"] != "live" or ctx["operator"] is not True or ctx["principal"] != "private-operator"
            or cli._desk_source(svc)["account"] != ctx["account_id"]):
        raise ValueError("FUNDING_SCOPE_INVALID")
    if svc["mode"] == "LIVE":
        if (ctx["owner"]["binding"] != cli._desk_binding(svc, ctx["status"])
                or time.monotonic_ns() >= ctx["watch_deadline"]):
            raise ValueError("FUNDING_BINDING_CHANGED")
        ctx["verify_endpoint"]()
    return cli, svc


def build(ctx, params, command_id, expires_at_ms):
    """Rebuilt on confirmation with the original server-issued command ID and expiry."""
    if not isinstance(params, dict) or not isinstance(params.get("action"), str):
        raise ValueError("FUNDING_INPUT_INVALID")
    action = params["action"]
    args = {key: value for key, value in params.items() if key != "action"}
    optional = {"authorize": {"allow_rotation", "instrument"}, "renew": {"max_principal", "task_limits", "strategy_id", "task_id"}}.get(action, set())
    if action not in _FIELDS or args.keys() - optional != _FIELDS[action]:
        raise ValueError("FUNDING_INPUT_INVALID")
    try:
        cli, svc = _desk(ctx)
        status, now = ctx["status"], ctx["now_ms"]
        if now >= expires_at_ms:
            raise ValueError("Expired review")
        if action in ("authorize", "renew", "revoke"):
            plan = _authorization(cli, svc, status, action, args, command_id, now)
            return plan, _terms(cli, plan, status, now)

        capital = status["capital"]
        if action != "exit" and (capital["grant_expired"] or capital["grant"]["expires_at_ms"] <= now):
            raise ValueError("Expired grant")
        if action == "transfer_position":
            args["financial_revision"] = _integer(args["financial_revision"])
            plan = cli.desk_position_transfer_plan(svc, status, command_id=command_id, **args)
            return plan, dict(strategy_id=args["strategy_id"], asset=args["asset"], amount="0", fee="0",
                              instrument=args["instrument"], sources=json.dumps(args["sources"], sort_keys=True))
        if action == "split":
            plan = cli.desk_split_plan(svc, status, command_id=command_id, now_ms=now,
                                       source_allocation_id=args["allocation_id"], allocations=args["allocations"])
        elif action == "exit":
            plan = cli.desk_exit_plan(svc, status, command_id=command_id, now_ms=now,
                                      expires_at_ms=expires_at_ms, **args)
        else:
            plan = cli.desk_principal_plan(svc, status, command_id=command_id, now_ms=now,
                                           action=_DRAW[action], **args)
        return plan, _posting_changes(cli, plan, capital)
    except (KeyError, ValueError, TypeError, AttributeError, OverflowError):
        raise ValueError("FUNDING_PLAN_BLOCKED") from None


def submit(ctx, plan):
    """Dispatch one revalidated plan. Never turn an absent operator reply into a retry."""
    cli, svc = _desk(ctx)
    original = {key: value for key, value in plan.items() if key != "review_sha256"}
    if (plan["review_sha256"] != cli._desk_digest(original)
            or plan["service_sha256"] != cli._desk_digest(svc) or plan["principal"] != "private-operator"):
        raise ValueError("FUNDING_PLAN_CHANGED")
    operation = plan["operation"]
    if svc["mode"] == "LIVE":
        binding = plan.get("desk_binding") or plan["grant"]["credential_binding"]
        if (ctx["owner"]["binding"] != binding
                or plan["request"]["action"] != ("AUTHORIZE" if operation == "RENEW" else operation)):
            raise ValueError("FUNDING_PLAN_CHANGED")
    if operation in PRINCIPAL_OPERATIONS:
        return ctx["call"](cli.desk_principal_confirmation(plan, plan["review_sha256"]))

    lane, domain, request = ctx["lane"], svc["domain"], plan["request"]
    member = dict(service_config=str(lane / "service.json"), control_config=str(lane / "control.json"),
                  account_id=domain["account"], credential_revision=plan["credential_revision"],
                  venue=domain["venue"], product=domain["product"], instrument=domain["instrument"],
                  asset=svc["quote"], principal=plan["principal"], request=request)
    if svc["mode"] == "LIVE":
        member["reviewed_desk_binding"] = binding
    if operation in ("AUTHORIZE", "RENEW"):
        command = "grant"
        payload = dict(batch_id=request["grant_id"], asset_limits={svc["quote"]: request["principal_limit"]},
                       lanes=[member])
        if operation == "RENEW" and ctx.get("replace_expired"):
            payload["replace_expired"] = ctx["replace_expired"]
    elif operation in ("REVOKE", "EXIT_PRINCIPAL"):
        command = "revoke" if operation == "REVOKE" else "exit-principal"
        payload = member
    else:
        raise ValueError("FUNDING_INPUT_INVALID")
    result = cli.native("myrmeon-control", "capital", command, request=payload)
    rows = result.get("members")
    if not isinstance(rows, list) or len(rows) != 1 or not isinstance(rows[0], dict):
        return dict(status="UNKNOWN")
    row = rows[0]
    if (row.get("account_id") != domain["account"] or row.get("principal") != plan["principal"]
            or any(row.get(k) != request[k] for k in ("command_id", "grant_id", "grant_generation"))):
        return dict(status="UNKNOWN")
    reply = row.get("reply")
    return reply if isinstance(reply, dict) else dict(status="UNKNOWN")
