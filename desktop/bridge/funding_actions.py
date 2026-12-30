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
    "exit_position": {"allocation_id", "instrument", "asset", "quantity", "financial_revision"},
}


def _integer(text):
    if not isinstance(text, str) or not re.fullmatch(r"0|[1-9][0-9]{0,18}", text):
        raise ValueError("FUNDING_INPUT_INVALID")
    return int(text)


def _text(value):
    return format(value, "f") if value else "0"


def _term_text(cli, value):
    return "OFF" if cli._desk_off(value) else str(value)


def _switched(cli, grant):
    return cli._desk_off(grant["principal_limit"]) or cli._desk_off(grant["expires_at_ms"])


def _terms(cli, plan, status, now):
    previous = status.get("capital", {}).get("grant")
    revoke = plan["operation"] == "REVOKE"
    preserve = plan["operation"] in {"UNCHANGED", "EXTEND_GRANT"}
    terms = previous if revoke or preserve else plan["request"]
    source = terms["principal_source"]
    changes = dict(grant_id=terms["grant_id"], grant_generation=str(terms["grant_generation"]),
                   expires_at_ms=_term_text(cli, terms["expires_at_ms"]),
                   max_principal=_term_text(cli, terms["principal_limit"]),
                   revoked=str(revoke).lower(),
                   instruments=", ".join(terms["instruments"]), rotations=", ".join(source["rotation_tasks"]),
                   asset=source["settlement_asset"], fee="0", amount="0")
    for name, rows in (("task_limits", terms["task_limits"]), ("strategies", source["strategies_by_task"])):
        changes[name] = json.dumps(rows, sort_keys=True, ensure_ascii=False)
    if previous:
        changes["previous_expires_at_ms"] = _term_text(cli, previous["expires_at_ms"])
        if preserve:
            changes.update(operation=plan["operation"], affected_strategies="")
            if plan["operation"] == "EXTEND_GRANT":
                changes["expires_at_ms"] = str(plan["request"]["expires_at_ms"])
            return changes
        capital = status["capital"]
        if plan["operation"] == "RENEW":
            changes["previous_max_principal"] = previous["principal_limit"]
            changes["committed"] = capital["allocated_principal"]
            changes["financial_revision"] = str(capital["source_balance"]["financial_revision"])
            changes["group_budgets"] = json.dumps({
                task: dict(previous_max_principal=previous["task_limits"].get(task, {}).get("max_principal", "0"),
                           max_principal=rule["max_principal"],
                           committed=capital["task_committed"].get(task, "0"))
                for task, rule in terms["task_limits"].items()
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
        if _switched(cli, grant):
            plan["grant_sha256"] = cli._desk_digest(grant)
        if svc["mode"] == "LIVE":
            plan["desk_binding"] = binding
        return dict(plan, review_sha256=cli._desk_digest(plan))

    terms = None
    if action == "authorize":
        task = dict(strategies=args["strategy_ids"], max_principal=args["task_limit"],
                    allow_rotation=args.get("allow_rotation", False),
                    allow_additional_principal=args["allow_additional_principal"])
        if "max_cumulative_notional" in args:
            task["max_cumulative_notional"] = args["max_cumulative_notional"]
        terms = dict(grant_id=args["grant_id"], principal_limit=args["max_principal"],
                     instruments=[args.get("instrument", svc["domain"]["instrument"])], tasks={args["task_id"]: task})
    extra = {}
    if action == "renew" and ("task_id" in args or "strategy_id" in args):
        extra["takeover"] = (args["task_id"], args["strategy_id"])
    expiry = args["expires_at_ms"]
    if action != "authorize" or not cli._desk_off(expiry):
        expiry = _integer(expiry)
    return cli.desk_authorization_plan(svc, status, **extra, command_id=command_id, now_ms=now, terms=terms,
                                       limit=args.get("max_principal") if action == "renew" else None,
                                       task_limits=args.get("task_limits"), expires_at_ms=expiry)


def extension_proof(cli, status):
    """Return only the current exact owner review for a deadline-only extension."""
    prior = status["capital"]["grant"]
    deadline = prior["expires_at_ms"]
    proof = status.get("grant_extension_review")
    if (not isinstance(proof, dict)
            or set(proof) != {"grant_id", "grant_generation", "auth_generation", "previous_expires_at_ms",
                              "reviewed_grant_digest", "grant_sha256"}
            or proof["grant_id"] != prior["grant_id"]
            or type(proof["grant_generation"]) is not int or proof["grant_generation"] != prior["grant_generation"]
            or type(proof["previous_expires_at_ms"]) is not int or proof["previous_expires_at_ms"] != deadline
            or type(proof["auth_generation"]) is not int or not 0 <= proof["auth_generation"] < 2**63
            or not isinstance(proof["reviewed_grant_digest"], str)
            or not re.fullmatch(r"[0-9a-f]{64}", proof["reviewed_grant_digest"])
            or proof["grant_sha256"] != cli._desk_digest(prior)):
        return None
    return proof


def _manual_renewal(cli, status, plan, now):
    """Classify the validated terms before allowing a replacement command."""
    capital = status["capital"]
    prior = capital["grant"]
    request = plan["request"]
    deadline = prior["expires_at_ms"]
    if capital["grant_expired"] or request["expires_at_ms"] < deadline:
        return plan

    # The runtime normalizes cash amounts. Compare all terms, including any
    # task policy fields, after restoring the original generation and expiry.
    candidate = dict(request, grant_generation=prior["grant_generation"], expires_at_ms=deadline,
                     **{k: prior[k] for k in ("principal", "credential_binding", "revoked")})
    del candidate["command_id"], candidate["action"]
    total = prior["principal_limit"]
    if not cli._desk_off(total):
        total = format(cli.decimal_cash(total).normalize(), "f")
    normalized = dict(prior, principal_limit=total,
                      task_limits={task: dict(rule, max_principal=format(
                          cli.decimal_cash(rule["max_principal"]).normalize(), "f"))
                          for task, rule in prior["task_limits"].items()})
    if cli._desk_digest(candidate) != cli._desk_digest(normalized):
        return plan
    if now >= deadline:
        raise ValueError("FUNDING_PLAN_CHANGED")

    review = {k: v for k, v in plan.items() if k not in {"request", "review_sha256"}}
    review.update(grant_sha256=cli._desk_digest(prior), preflight_expires_at_ms=deadline)
    if request["expires_at_ms"] == deadline:
        review.update(operation="UNCHANGED", command_id=request["command_id"])
    else:
        proof = extension_proof(cli, status)
        if proof is None:
            raise ValueError("FUNDING_PLAN_CHANGED")
        command = dict(proof, action="EXTEND_GRANT", command_id=request["command_id"],
                       expires_at_ms=request["expires_at_ms"])
        del command["grant_sha256"]
        review.update(operation="EXTEND_GRANT", request=command)
    return dict(review, review_sha256=cli._desk_digest(review))


def _posting_changes(cli, svc, plan, capital):
    cash = cli.decimal_cash
    request, book = plan["request"], plan["allocation"]
    task, source, grant = plan["task_id"], plan["source_balance"], plan["grant"]
    free = cash(source["free"])
    total_off = cli._desk_off(grant["principal_limit"])
    if total_off != cli._desk_off(plan["remaining_principal"]):
        raise ValueError("Inconsistent grant capacity")
    remaining = None if total_off else cash(plan["remaining_principal"])
    task_remaining = cash(plan["task_remaining"])
    managed = cash(book["managed_principal"]) if book else cash("0")
    changes = dict(task_id=task, strategy_id=plan["strategy_id"], grant_id=grant["grant_id"],
                   allocation_id=book["allocation_id"] if book else request["allocation_id"],
                   asset=source["asset"], fee="0", manual_before=_text(free),
                   grant_before="OFF" if total_off else _text(remaining), task_before=_text(task_remaining),
                   managed_before=_text(managed), loss=book["revolving"]["principal_loss"] if book else "0",
                   surplus=book["surplus"] if book else "0")
    if total_off:
        changes["max_principal"] = "OFF"
    if cli._desk_off(grant["expires_at_ms"]):
        changes["expires_at_ms"] = "OFF"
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
            changes["task_before"] = "0"
            task_remaining = cash("0")
            if not total_off:
                changes["grant_before"] = "0"
                remaining = cash("0")
        else:
            if not total_off:
                remaining = max(0, cash(grant["principal_limit"]) - cash(capital["allocated_principal"]) + principal)
            task_remaining = max(0, cash(grant["task_limits"][task]["max_principal"])
                                 - (cash(plan["task_committed"]) if plan["task_committed"] is not None else 0)
                                 + principal)
    else:
        limits = {"manual": free}
        if total_off:
            limits["service"] = cash(svc["capital"]["cap"]) - cash(plan["allocated_principal"])
        else:
            limits["grant"] = remaining
        limits["task"] = task_remaining
        if "funding_limit" in source and cash(source["funding_limit"]) < free:
            limits["funding_limit"] = cash(source["funding_limit"])
        amount = cash(request["amount"])
        free -= amount
        if not total_off:
            remaining -= amount
        task_remaining -= amount
        managed += amount
        changes["allow_additional_principal"] = str((book or request)["allow_additional_principal"]).lower()
    maximum = min(limits.values())
    changes.update(amount=_text(amount), managed_after=_text(managed), manual_after=_text(free),
                   task_after=_text(task_remaining), grant_after="OFF" if total_off else _text(remaining),
                   maximum=_text(maximum),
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


def _replacement_digest(cli, impact, revision):
    """Canonical owner precondition for a reviewed desk replacement."""
    if type(revision) is not int or not 0 <= revision < 2**63:
        raise ValueError("FUNDING_BINDING_CHANGED")
    return cli._desk_digest(dict(schema="myrmeon-desk-replacement/1",
                                 financial_revision=revision, impact=impact))


def _task_addition(cli, svc, status, args, command_id, now):
    """Review a single new Task without changing any prior delegation or posting cash."""
    from contract_funding import _replacement_impact

    cap = status["capital"]
    balance = cap["source_balance"]
    if (svc["mode"] != "LIVE_CONTROLLED" or cap["grant_expired"] is not True or status["workers"] != []
            or status["available_command_id"] != command_id or cap["pending_return_principal"] != "0"
            or balance["funding_evidence_ready"] is not False or balance["exit_evidence_ready"] is not True):
        raise ValueError("FUNDING_PLAN_BLOCKED")
    prior = cap["grant"]
    task, strategy = args["task_id"], args["strategy_id"]
    if (task in prior["task_limits"] or set(cap["task_committed"]) - set(prior["task_limits"])
            or any(book["strategy_id"] == strategy for book in cap["allocations"])):
        raise ValueError("FUNDING_PLAN_BLOCKED")
    impact = _replacement_impact(cli, status, cli._desk_binding(svc, status), now)
    digest = _replacement_digest(cli, impact, balance["financial_revision"])
    if digest != status["reviewed_replacement_digest"]:
        raise ValueError("FUNDING_PLAN_CHANGED")

    # Start from an unchanged renewal. Native control restores the principal
    # and binding, and CapitalGrant::to_json includes the revocation flag.
    plan = cli.desk_authorization_plan(svc, status, command_id=command_id, now_ms=now,
                                       expires_at_ms=_integer(args["expires_at_ms"]))
    request = plan["request"]
    request["task_limits"][task] = dict(max_principal=format(cli.decimal_cash(args["task_limit"]).normalize(), "f"),
                                        allow_additional_principal=False)
    request["principal_source"]["strategies_by_task"][task] = [strategy]
    cli._desk_check_terms(svc, cli._desk_source(svc), request)
    grant = {key: value for key, value in request.items() if key not in ("action", "command_id")}
    grant.update(principal=prior["principal"], credential_binding=prior["credential_binding"], revoked=False)
    request["reviewed_replacement_digest"] = cli._desk_digest(dict(
        schema="myrmeon-desk-task-addition/1", prior_review_sha256=digest, next_grant_sha256=cli._desk_digest(grant)))
    del plan["review_sha256"]
    plan["preflight_expires_at_ms"] = request["expires_at_ms"]
    return dict(plan, review_sha256=cli._desk_digest(plan))


def build(ctx, params, command_id, expires_at_ms):
    """Rebuilt on confirmation with the original server-issued command ID and expiry."""
    if not isinstance(params, dict) or not isinstance(params.get("action"), str):
        raise ValueError("FUNDING_INPUT_INVALID")
    action = params["action"]
    args = {key: value for key, value in params.items() if key != "action"}
    addition = action == "renew" and "task_limit" in args
    optional = {"authorize": {"allow_rotation", "instrument", "max_cumulative_notional"}, "renew": {"max_principal", "task_limits", "strategy_id", "task_id"}}.get(action, set())
    if addition:
        if "takeover_impact" in ctx or set(args) != {"expires_at_ms", "task_id", "strategy_id", "task_limit"}:
            raise ValueError("FUNDING_INPUT_INVALID")
    elif action not in _FIELDS or args.keys() - optional != _FIELDS[action]:
        raise ValueError("FUNDING_INPUT_INVALID")
    try:
        cli, svc = _desk(ctx)
        status, now = ctx["status"], ctx["now_ms"]
        if now >= expires_at_ms:
            raise ValueError("Expired review")
        if action == "renew":
            grant = status["capital"]["grant"]
            # An unchanged finite deadline can still be extended under the owner's proof.
            # A disabled term has no renewal, and a switched grant cannot be replaced here.
            if (cli._desk_off(grant["expires_at_ms"]) or cli._desk_off(args.get("max_principal"))
                    or cli._desk_off(grant["principal_limit"]) and (
                        addition or "takeover_impact" in ctx or set(args) != {"expires_at_ms"})):
                raise ValueError("FUNDING_PLAN_BLOCKED")
        if addition:
            plan = _task_addition(cli, svc, status, args, command_id, now)
            return plan, dict(_terms(cli, plan, status, now), task_id=args["task_id"], strategy_id=args["strategy_id"])
        if action in ("authorize", "renew", "revoke"):
            plan = _authorization(cli, svc, status, action, args, command_id, now)
            if action == "renew" and "takeover_impact" in ctx:
                # Only the trusted takeover flow supplies this context. Rebuild
                # the command and review digest on preview and confirmation.
                original = {k: v for k, v in plan.items() if k != "review_sha256"}
                if cli._desk_digest(original) != plan["review_sha256"] or plan["operation"] != "RENEW":
                    raise ValueError("FUNDING_PLAN_CHANGED")
                digest = _replacement_digest(cli, ctx["takeover_impact"],
                                             status["capital"]["source_balance"]["financial_revision"])
                original["request"] = dict(plan["request"], reviewed_replacement_digest=digest)
                plan = dict(original, review_sha256=cli._desk_digest(original))
            elif action == "renew":
                plan = _manual_renewal(cli, status, plan, now)
                if cli._desk_off(grant["principal_limit"]) and plan["operation"] == "RENEW":
                    raise ValueError("FUNDING_PLAN_BLOCKED")
            return plan, _terms(cli, plan, status, now)

        capital = status["capital"]
        if action == "exit_position":
            args["financial_revision"] = _integer(args["financial_revision"])
            plan = cli.desk_exit_position_plan(svc, status, command_id=command_id, now_ms=now,
                                               expires_at_ms=expires_at_ms, **args)
            source = plan["strategy_id"]
            free = plan["inventory"]["free_by_strategy"]
            quantity = cli.decimal_cash(plan["request"]["quantity"])
            available, desk = cli.decimal_cash(free[source]), cli.decimal_cash(free["desk-tickets"])
            return plan, dict(strategy_id=source, allocation_id=args["allocation_id"],
                              instrument=args["instrument"], asset=args["asset"], quantity=_text(quantity),
                              available_before=_text(available), available_after=_text(available - quantity),
                              desk_before=_text(desk), desk_after=_text(desk + quantity),
                              financial_revision=str(args["financial_revision"]))
        if action != "exit" and (capital["grant_expired"] or not cli._desk_current(capital["grant"], now)):
            raise ValueError("Expired grant")
        if action == "transfer_position":
            if _switched(cli, capital["grant"]):
                raise ValueError("FUNDING_PLAN_BLOCKED")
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
        return plan, _posting_changes(cli, svc, plan, capital)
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
    if operation == "UNCHANGED":
        raise ValueError("FUNDING_INPUT_INVALID")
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
    elif operation == "EXTEND_GRANT":
        command, payload = "extend", member
    elif operation == "EXIT_POSITION" and svc["mode"] == "LIVE_CONTROLLED":
        command, payload = "exit-position", member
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
            or type(row.get("grant_generation")) is not int
            or any(row.get(k) != request[k] for k in ("command_id", "grant_id", "grant_generation"))):
        return dict(status="UNKNOWN")
    reply = row.get("reply")
    if operation == "EXTEND_GRANT":
        return extension_reply(cli, request, reply)
    return reply if isinstance(reply, dict) else dict(status="UNKNOWN")


def extension_reply(cli, request, reply):
    """Require the original journal effect on direct dispatch and original-ID lookup."""
    unknown = dict(status="UNKNOWN")
    if not isinstance(reply, dict) or reply.get("command_id", request["command_id"]) != request["command_id"]:
        return unknown
    if reply.get("status") in ("BLOCKED", "REJECTED", "STALE"):
        return reply
    receipt = reply.get("receipt")
    if (reply.get("status") not in ("DURABLE", "AWAITING_JOURNAL")
            or not isinstance(receipt, dict) or receipt.get("command_id") != request["command_id"]
            or receipt.get("command_digest") != cli._desk_digest(request)
            or type(receipt.get("epoch")) is not int or not 0 <= receipt["epoch"] < 2**63
            or type(receipt.get("sequence")) is not int or not 0 < receipt["sequence"] < 2**63
            or not isinstance(receipt.get("event_id"), str) or not re.fullmatch(r"[0-9a-f]{64}", receipt["event_id"])):
        return unknown
    effect = receipt.get("effect")
    if (not isinstance(effect, dict) or effect.get("credits") != []
            or set(effect) - {"grant_extension", "credits", "financial_revision_before", "financial_revision_after"}
            or cli._desk_digest(effect.get("grant_extension")) != receipt["command_digest"]):
        return unknown
    if "financial_revision_before" in effect or "financial_revision_after" in effect:
        before = effect.get("financial_revision_before")
        after = effect.get("financial_revision_after")
        if type(before) is not int or type(after) is not int or not 0 <= before < after < 2**63:
            return unknown
    return reply
