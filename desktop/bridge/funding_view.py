"""Read-only desktop view of authenticated native replies. Never authorizes a write."""
from decimal import Decimal, localcontext
import re
import time


def _object(value):
    return value if isinstance(value, dict) else {}


def _amount(value):
    if isinstance(value, str) and re.fullmatch(r"-?(0|[1-9][0-9]{0,17})(\.[0-9]{1,8})?", value):
        return value
    return None


def _positive(value):
    return bool(_amount(value)) and Decimal(value) > 0


def _bool(value):
    return value if type(value) is bool else None


def _ids(values):
    return [v for v in values if isinstance(v, str) and v] if isinstance(values, list) else []


def _risk(policy, account=None):
    state = _object(policy.get("state"))
    valuation = _object(policy.get("valuation"))
    row = dict(restricted=_bool(policy.get("restricted")), latched=_bool(policy.get("loss_latched")),
               fresh=_bool(policy.get("valuation_fresh")))
    if account is not None:
        row.update(restricted=_bool(account.get("account_restricted")),
                   latched=_bool(account.get("account_loss_latched")),
                   fresh=_bool(account.get("account_valuation_fresh")))
    for key, item in (("daily_loss", state), ("net_daily_loss", valuation), ("equity", valuation)):
        if _amount(item.get(key)):
            row[key] = item[key]
    for key, value in (("drawdown_bps", state.get("drawdown_bps")),
                       ("current_drawdown_bps", valuation.get("drawdown_bps"))):
        if type(value) is int:
            row[key] = value
    if type(valuation.get("at_ns")) is int:
        row["valuation_at_ns"] = str(valuation["at_ns"])
    if type((account or policy).get("revision")) is int:
        row["revision"] = str((account or policy)["revision"])
    return row


def _read_risk(ctx, view):
    # The account observation includes strategy loss limits. Avoid one RPC per book.
    try:
        reply = _object(ctx["call"]({"action": "RISK_STATUS", "scope": "account"}))
    except (ValueError, OSError, RuntimeError):
        reply = {}
    if (reply.get("type") != "CAPITAL_RESULT" or reply.get("status") != "OK"
            or reply.get("scope") != "account"):
        view["missing_evidence"].append("RISK_UNAVAILABLE")
        return None, False
    risk = view["risk"] = _risk(_object(reply.get("policy")), reply)
    if risk["fresh"] is False:
        view["blocked_reasons"].append("STALE_VALUATION")
    if risk["restricted"] is True:
        view["blocked_reasons"].append("RISK_RESTRICTED")
    policy = reply.get("policy")
    if "policy" in reply and (policy is None or isinstance(policy, dict)):
        risk["configured"] = policy is not None
    observed = (risk["fresh"] is True or
                ("policy" in reply and policy is None and "account_valuation_fresh" in reply
                 and reply["account_valuation_fresh"] is None))
    clear = (observed and risk["restricted"] is False and risk["latched"] is False
             and reply.get("risk_increase") == "REQUIRES_ORDER_CHECKS")
    limits = _object(reply.get("observer")).get("loss_limits")
    return limits if isinstance(limits, dict) else None, clear


def _book(row, cap, limits, contracts):
    task, strategy = row["task_id"], row["strategy_id"]
    rule = cap["grant"]["task_limits"][task]
    rev = _object(row.get("revolving"))
    book = dict(allocation_id=row["allocation_id"], strategy_id=strategy, task_id=task,
                principal=_amount(row.get("managed_principal") if "principal_source" in cap["grant"] else row.get("principal")),
                committed=_amount(row.get("principal")), free=_amount(row.get("free_cash")),
                reinvested=_amount(row.get("available_reinvestment") if rev else row.get("reinvested_profit")),
                loss=_amount(rev.get("principal_loss")), retained=_amount(row.get("retained_profit")),
                profit=_amount(row.get("net_realized_profit")), other_cash=_amount(rev.get("protected_recovery")),
                returnable=None, allowed_actions=[], blocked_reasons=[])
    for key, value in (("profit_high_water", row.get("profit_high_water")),
                       ("task_limit", rule.get("max_principal")),
                       ("task_remaining", _object(cap.get("task_remaining")).get(task))):
        if _amount(value):
            book[key] = value
    # STATUS omits the policy when unset. A configured manual policy omits
    # both scheduling fields. Never manufacture the next run from wall time.
    policy = _object(row.get("profit_policy"))
    if "profit_policy" not in row:
        book["schedule"] = "UNSET"
    elif type(policy.get("reinvest_bps")) is int and 0 <= policy["reinvest_bps"] <= 10000:
        book["reinvest_bps"] = policy["reinvest_bps"]
        if "period_ms" not in policy and "next_due_ms" not in policy:
            book["schedule"] = "MANUAL"
        elif all(type(policy.get(k)) is int and 0 < policy[k] <= 8640000000000000
                 for k in ("period_ms", "next_due_ms")):
            book.update(schedule="PERIODIC", period_ms=policy["period_ms"], next_due_ms=policy["next_due_ms"])
    sequence = row.get("settlement_sequence")
    if type(sequence) is int and 0 <= sequence < 2**64:
        book["settlement_sequence"] = str(sequence)
    if type(row.get("financial_revision")) is int:
        book["revision"] = str(row["financial_revision"])
    if "strategy:" + strategy in limits:
        book["risk"] = _risk(_object(limits["strategy:" + strategy]))
    if row["allocation_id"] in contracts:
        book["contract"] = contracts[row["allocation_id"]]
    return book


def _strategy_clear(book):
    risk = book.get("risk")
    return risk is None or (risk["restricted"] is False and risk["latched"] is False and risk["fresh"] is True)


def _desk_actions(ctx, view, cap, balance, clear):
    cli = ctx["cli"]
    controlled = ctx["svc"]["mode"] == "LIVE_CONTROLLED"
    grant = cap["grant"]
    source = grant["principal_source"]
    owners = source["strategies_by_task"]
    used = {row["strategy_id"] for row in cap["allocations"]}
    targets = {task: set(ids) - used for task, ids in owners.items()}
    actions = view["allowed_actions"]
    if not grant["revoked"]:
        if clear and grant["grant_generation"] < 2**63 - 1:
            actions.append("renew")
        actions.append("revoke")
    active = not grant["revoked"] and ctx["now_ms"] < grant["expires_at_ms"]
    if controlled and active and clear:
        # No allocation_id here. The operator can check a plan, never start it.
        if any(targets.values()):
            actions.append("contract_check")
        for book in view["books"]:
            if _strategy_clear(book):
                book["allowed_actions"].append("risk_set")
    if not active:
        view["blocked_reasons"].append("GRANT_INACTIVE")
    if (balance.get("funding_evidence_ready") is not active
            or balance.get("exit_evidence_ready", False) is not (not active)
            or type(balance.get("financial_revision")) is not int
            or cap.get("pending_return_principal") != "0"):
        view["blocked_reasons"].append("RECONCILE_REQUIRED")
        return
    available = active and clear and _positive(balance.get("free")) and _positive(cap.get("remaining_principal"))
    eligible = []
    for task, rule in grant["task_limits"].items():
        known = task in cap["task_committed"]
        if (available and targets[task] and _positive(cap["task_remaining"].get(task))
                and (not known or (rule["allow_additional_principal"] and task in source["rotation_tasks"]))):
            eligible.append(task)
    if eligible:
        actions.append("allocate")
    if len(eligible) == 1:
        # The one eligible task has a single ceiling across all its approved
        # strategies. Select an existing bound. Never infer cash from positions.
        task = eligible[0]
        bounds = (balance["free"], cap["remaining_principal"], cap["task_remaining"][task],
                  grant["task_limits"][task]["max_principal"])
        view["allocatable"] = min(bounds, key=cli.decimal_cash)
    for book, row in zip(view["books"], cap["allocations"]):
        task = row["task_id"]
        options = book["allowed_actions"]
        if (row.get("financial_revision") != balance["financial_revision"]
                or row.get("financial_view_unavailable_reason") or book["profit"] is None
                or row.get("deployed_capital") != "0" or row["revolving"].get("deficit") != "0"
                or "contract" in book):
            book["blocked_reasons"].append("RECONCILE_REQUIRED")
            continue
        increase = clear and _strategy_clear(book)
        if controlled and active and increase:
            options.append("profit_policy")
            if ("reinvest_bps" in book and book["reinvest_bps"] <= grant["max_reinvest_bps"]
                    and "profit_high_water" in book and Decimal(book["profit"]) > Decimal(book["profit_high_water"])):
                options.append("settle")
        if active and increase:
            if (available and row.get("allow_additional_principal") is True
                    and grant["task_limits"][task]["allow_additional_principal"] is True
                    and _positive(book.get("task_remaining"))):
                bounds = (balance["free"], cap["remaining_principal"], cap["task_remaining"][task],
                          grant["task_limits"][task]["max_principal"])
                book["top_up_limit"] = min(bounds, key=cli.decimal_cash)
                options.append("add")
        try:
            limit = cli._desk_return_limit(cap, task, row)
        except (KeyError, ValueError, TypeError):
            book["blocked_reasons"].append("RECONCILE_REQUIRED")
            continue
        book["returnable"] = format(limit, "f")
        if limit > 0:
            options.append("return" if active else "exit")
            if active and increase and task in source["rotation_tasks"] and len(targets[task]) >= 2:
                options.append("split")


def _total(books, key):
    # Display only, after checking the complete private single-asset snapshot.
    if not books or any(book[key] is None or book[key].startswith("-") for book in books):
        return None
    with localcontext() as context:
        context.prec = 40
        return format(sum(Decimal(book[key]) for book in books), "f")


def _balance(view, source, balance, personal):
    if balance["book"] != source["book"] or balance["asset"] != source["settlement_asset"]:
        raise ValueError("UNVERIFIED_SCOPE")
    if personal and (type(balance.get("financial_revision")) is not int or balance["financial_revision"] < 0
                     or type(balance.get("funding_evidence_ready")) is not bool
                     or any(_amount(balance.get(k)) is None for k in ("free", "reserved", "settlement_due"))):
        raise ValueError("UNVERIFIED_SCOPE")
    view["manual_free"] = _amount(balance.get("free"))
    if type(balance.get("financial_revision")) is int:
        view["revision"] = str(balance["financial_revision"])
    for key in ("reserved", "settlement_due"):
        if _amount(balance.get(key)):
            view[key] = balance[key]


def _project(ctx, view):
    status = ctx["status"]
    live = ctx["environment"] == "live"
    unavailable = status.get("status") == "BLOCKED"
    if (not ctx.get("principal") or (status.get("type") != "CAPITAL_RESULT" and status != {"status": "BLOCKED"})
            or ctx["environment"] not in ("live", "paper")
            or live and (ctx.get("operator") is not True or ctx["principal"] != "private-operator")):
        raise ValueError("UNVERIFIED_SCOPE")
    svc = ctx["svc"]
    cli = ctx["cli"]
    if not live and svc["mode"] != "PAPER":
        raise ValueError("UNVERIFIED_SCOPE")
    source = cli._desk_source(svc) if live else None
    if live and source["account"] != ctx["account_id"]:
        raise ValueError("UNVERIFIED_SCOPE")
    personal = svc["mode"] == "LIVE"
    if personal:
        if ctx["owner"]["binding"] != cli._desk_binding(svc, status):
            raise ValueError("UNVERIFIED_SCOPE")
        view["personal"] = ctx["personal"]
    view["asset"] = svc.get("quote") if isinstance(svc.get("quote"), str) else None
    cap = _object(status.get("capital"))
    grant = _object(cap.get("grant"))
    fixed = _object(svc.get("capital"))
    # An authenticated prepared Paper contract uses a fixed simulation cap.
    # It has no revolving allocation totals. Never infer a spendable balance.
    if (not live and unavailable and fixed.get("policy") == "FIXED_CAPITAL"
            and _positive(fixed.get("cap")) and _object(ctx.get("paper_status")).get("single_execution")
            and not cap):
        view.update(paper_fixed_cap=fixed["cap"], contracts=_ids(ctx.get("contracts")),
                    approvals=_ids(ctx.get("approvals")))
        view["allowed_actions"] = [a for a in _ids(ctx.get("paper_actions"))
                                   if a in ("paper_recovery", "paper_once")]
        if view["allowed_actions"]:
            view["stage"] = "READY"
        return
    if status["status"] == "OK":
        # A task capability reply omits the owner grant. Never use its rows as an account.
        if ("task_id" in cap or cap.get("truncated", False) is not False or status.get("truncated", False) is not False
                or grant.get("principal") != ctx["principal"]
                or type(grant["expires_at_ms"]) is not int or type(grant["revoked"]) is not bool
                or type(grant["max_reinvest_bps"]) is not int or not isinstance(grant["grant_id"], str)
                or not isinstance(cap["allocations"], list)):
            raise ValueError("UNVERIFIED_SCOPE")
        if live:
            if grant["credential_binding"] != cli._desk_binding(svc, status):
                raise ValueError("UNVERIFIED_SCOPE")
            cli._desk_check_terms(svc, source, grant)
        if cap.get("projection") != "DURABLE" or cap.get("pending", True) is not None:
            view.update(stage="PENDING", blocked_reasons=["PENDING_JOURNAL"],
                        in_transit=_amount(cap.get("pending_return_principal")))
            return
        if live:
            cli._confirmed_desk_grant(status, grant["credential_binding"],
                                      exit_at_ms=ctx["now_ms"] if grant["revoked"] else None)
            if personal and (status["workers"] != [] or cap["contracts"] != []):
                raise ValueError("UNVERIFIED_SCOPE")
    elif unavailable:
        view["blocked_reasons"].append("CAPITAL_UNAVAILABLE")
        if live:
            return
        grant = {}
    elif (status["status"] != "UNBOUND"
          or set(status) != ({"type", "status", "desk_binding", "source_balance"} if personal else {"type", "status"})):
        view["blocked_reasons"].append("CAPITAL_UNAVAILABLE")
        return
    elif personal:
        balance = status["source_balance"]
        _balance(view, source, balance, True)
        if balance["funding_evidence_ready"] is not True or balance.get("exit_evidence_ready") is not False:
            view["blocked_reasons"].append("RECONCILE_REQUIRED")
            return

    limits, clear = (None, False) if unavailable else _read_risk(ctx, view)
    if personal and (limits is None or "configured" not in view["risk"]
                     or view["risk"]["restricted"] is None or view["risk"]["latched"] is None
                     or time.monotonic_ns() >= ctx["watch_deadline"]):
        raise ValueError("UNVERIFIED_SCOPE")
    actions = view["allowed_actions"]
    if not live:
        actions.extend(action for action in _ids(ctx.get("paper_actions"))
                       if action in ("paper_recovery", "paper_once"))
        view.update(contracts=_ids(ctx.get("contracts")), approvals=_ids(ctx.get("approvals")))
    if not grant:
        if live and clear:
            actions.append("authorize")
    else:
        view["grant"] = dict(grant_id=grant["grant_id"], expires_at_ms=grant["expires_at_ms"],
                             revoked=grant["revoked"], max_reinvest_bps=grant["max_reinvest_bps"],
                             remaining=_amount(cap.get("remaining_principal")))
        if _amount(grant.get("principal_limit")):
            view["grant"]["principal_limit"] = grant["principal_limit"]
        view["tasks"] = list(grant["task_limits"])
        contracts = {item["allocation_id"]: item["contract_id"] for item in cap.get("contracts", [])
                     if isinstance(item.get("contract_id"), str)}
        seen = set()
        for row in cap["allocations"]:
            if (any(not isinstance(row[k], str) or not row[k] for k in ("allocation_id", "strategy_id", "task_id"))
                    or row["allocation_id"] in seen or row["strategy_id"] in view["strategies"]
                    or live and row["strategy_id"] not in grant["principal_source"]["strategies_by_task"][row["task_id"]]):
                raise ValueError("UNVERIFIED_SCOPE")
            seen.add(row["allocation_id"])
            view["strategies"].append(row["strategy_id"])
            book = _book(row, cap, limits or {}, contracts)
            if not live and not grant["revoked"] and ctx["now_ms"] < grant["expires_at_ms"]:
                options = _object(ctx.get("paper_book_actions")).get(row["allocation_id"])
                book["allowed_actions"].extend(a for a in _ids(options) if a in ("contract_check", "paper_activate", "paper_once"))
            view["books"].append(book)
        if live:
            balance = cap["source_balance"]
            _balance(view, source, balance, personal)
            view["strategies"] = sorted(s for ids in grant["principal_source"]["strategies_by_task"].values() for s in ids)
            view.update(in_transit=_amount(cap.get("pending_return_principal")),
                        managed_principal=_total(view["books"], "principal"), loss=_total(view["books"], "loss"),
                        allocatable=None)
            if not view["books"] and cap.get("allocated_principal") == "0":
                view["managed_principal"] = cap["allocated_principal"]
            _desk_actions(ctx, view, cap, balance, clear)
        # Only a complete observer map can distinguish an unset policy from missing evidence.
        # Attach presentation fields after computing permissions.
        if limits is not None:
            for book in view["books"]:
                key = "strategy:" + book["strategy_id"]
                if key not in limits:
                    book["risk"] = dict(configured=False, fresh=None, latched=None, restricted=None)
                elif isinstance(limits[key], dict):
                    book["risk"]["configured"] = True
    if view["managed_principal"] is None or view["manual_free"] is None:
        view["missing_evidence"].append("MISSING_TOTALS")
    if view["allocatable"] is None:
        view["missing_evidence"].append("MISSING_LIMIT")
    if actions or any(b["allowed_actions"] for b in view["books"]):
        view["stage"] = "READY"


def project(ctx):
    empty = dict(environment=ctx["environment"], account_id=ctx["account_id"], observed_at_ms=ctx["now_ms"],
                 revision="", stage="BLOCKED", asset=None, manual_free=None, managed_principal=None,
                 allocatable=None, loss=None, in_transit=None)
    view = dict(empty, books=[], strategies=[], tasks=[], allowed_actions=[], blocked_reasons=[], missing_evidence=[])
    try:
        _project(ctx, view)
    except (KeyError, TypeError, ValueError, AttributeError, IndexError):
        if "fallback" in ctx:
            return ctx["fallback"]
        return dict(empty, books=[], strategies=[], tasks=[], allowed_actions=[],
                    blocked_reasons=["UNVERIFIED_SCOPE"], missing_evidence=[])
    if "fallback" in ctx and "CAPITAL_UNAVAILABLE" in view["blocked_reasons"]:
        return ctx["fallback"]
    return view
