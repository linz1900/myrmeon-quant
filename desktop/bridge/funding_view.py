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


def account_snapshot(asset, summary=None):
    """Display only the observed wallet, never ledger cash or order capacity."""
    result = dict(source="ACCOUNT_WATCH", asset=asset, observed_at_ms=None,
                  available=None, locked=None, total=None, external_hold=None, external_fee_bound=None,
                  external_count=None, open_orders=None, settlement_pending=None, other_assets=None)
    if summary is None:
        return result
    resource = _object(summary.get("resource"))
    generation = summary.get("auth_generation")
    last = summary.get("last_sync_at_ns")
    epoch = _object(summary.get("watch")).get("epoch")
    stale, unavailable = resource.get("stale_assets"), resource.get("unavailable_assets")
    if (resource.get("conflict", True) is not None
            or type(epoch) is not int or epoch < 0 or type(resource.get("epoch")) is not int or resource["epoch"] != epoch
            or type(generation) is not int or generation < 0
            or type(resource.get("generation")) is not int or resource["generation"] != generation
            or type(last) is not int or last <= 0
            or type(resource.get("observed_wall_ns")) is not int or resource["observed_wall_ns"] != last
            or not all(isinstance(rows, list) and all(isinstance(v, str) for v in rows)
                       for rows in (stale, unavailable))):
        return result

    def count(value):
        return value if type(value) is int and 0 <= value <= 2**53 - 1 else None

    def quantity(value):
        return _amount(value) if isinstance(value, str) and not value.startswith("-") else None

    assets = _object(resource.get("assets"))
    holds = _object(resource.get("external_holds"))
    fees = _object(resource.get("external_fee_bounds"))
    unknown = set(stale).union(unavailable)

    def asset_row(name):
        row = _object(assets.get(name)) if name not in unknown else {}
        return dict(asset=name, available=quantity(row.get("available")), locked=quantity(row.get("locked")),
                    total=quantity(row.get("total")), external_hold=quantity(holds.get(name)) if row else None,
                    external_fee_bound=quantity(fees.get(name)) if row else None)

    coverage = _object(summary.get("coverage"))
    result.update(asset_row(asset), observed_at_ms=last // 1_000_000,
                  open_orders=count(coverage.get("open_orders")), external_count=count(resource.get("external_count")),
                  settlement_pending=_bool(summary.get("settlement_pending")))
    # The watch covers a bounded set of assets, not necessarily the entire
    # wallet. Never interpret a missing or partial list as an empty wallet.
    names = coverage.get("balance_assets")
    if (isinstance(names, list) and asset in names and len(names) == len(assets)
            and all(isinstance(v, str) and re.fullmatch(r"[A-Za-z0-9._:/-]{1,128}", v) for v in names)
            and set(names) == assets.keys()):
        result["other_assets"] = [asset_row(name) for name in names if name != asset] or None
    return result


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
    if account is not None:
        rate = valuation.get("day_return_bps")
        row["day_return_bps"] = rate if type(rate) is int and abs(rate) <= 2**53 - 1 else None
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
    sources = _object(row.get("principal_sources"))
    initial = sources.get("initial")  # split_in is cumulative, not a valid opening snapshot.
    profit = row.get("book_realized_profit") if rev else row.get("net_realized_profit")
    book = dict(allocation_id=row["allocation_id"], strategy_id=strategy, task_id=task,
                initial_principal=initial if _positive(initial) else None,
                unrealized_profit=_amount(row.get("unrealized_profit")),
                principal=_amount(row.get("managed_principal") if "principal_source" in cap["grant"] else row.get("principal")),
                committed=_amount(row.get("principal")), free=_amount(row.get("free_cash")),
                net_inflow=_amount(row.get("net_inflow")), deployed=_amount(row.get("deployed_capital")),
                allow_additional_principal=_bool(row.get("allow_additional_principal")),
                loss=_amount(rev.get("principal_loss")), surplus=_amount(row.get("surplus")),
                quote_realized_net=_amount(rev.get("net")),
                profit=None if row.get("financial_view_unavailable_reason") else _amount(profit), trading_limit=_amount(row.get("trading_limit")),
                returnable=None, allowed_actions=[], blocked_reasons=[])
    for key, value in (
                       ("task_limit", rule.get("max_principal")),
                       ("task_remaining", _object(cap.get("task_remaining")).get(task))):
        if _amount(value):
            book[key] = value
    if type(row.get("financial_revision")) is int:
        book["revision"] = str(row["financial_revision"])
    if "strategy:" + strategy in limits:
        book["risk"] = _risk(_object(limits["strategy:" + strategy]))
    if row.get("account_task_v1") == task and rev.get("account_free_v1") is True:
        book["account_task_v1"] = task
    if row["allocation_id"] in contracts:
        book["contract"] = contracts[row["allocation_id"]]
    return book


def _strategy_clear(book):
    risk = book.get("risk")
    return risk is None or (risk["restricted"] is False and risk["latched"] is False and risk["fresh"] is True)


def _prediction_funding_verified(ctx, balance):
    limit = _amount(balance.get("funding_limit"))
    free = _amount(balance.get("free"))
    if not limit or not free or not 0 <= Decimal(limit) <= Decimal(free):
        return False
    if ctx["svc"]["mode"] == "LIVE":
        snapshot = ctx["personal"]["account_snapshot"]
        return all(snapshot[key] is not None for key in ("available", "locked", "total"))
    return True


def _contracts(cli, cap, workers, now_ms):
    # STATUS is owner-scoped. A recovered contract can have no running Worker.
    # Reject orphaned or ambiguous ownership before offering any cash movement.
    grant = cap["grant"]
    books = {row["allocation_id"]: row for row in cap["allocations"]}
    contracts, refs, bound = {}, set(), {}
    if not isinstance(cap["contracts"], list) or not isinstance(workers, list):
        raise ValueError("UNVERIFIED_SCOPE")
    for contract in cap["contracts"]:
        strategy, ref = contract["strategy_id"], contract["contract_id"]
        book = books[contract["allocation_id"]]
        if (book["strategy_id"] != strategy or strategy in contracts
                or not isinstance(ref, str) or not ref or ref in refs or contract["kind"] != "CONTINUOUS"
                or type(contract["expires_at_ms"]) is not int or contract["expires_at_ms"] <= 0
                or contract["grant_id"] != grant["grant_id"] or type(contract["grant_generation"]) is not int
                or not 0 < contract["grant_generation"] <= grant["grant_generation"]):
            raise ValueError("UNVERIFIED_SCOPE")
        contracts[strategy] = contract
        refs.add(ref)
        if cli.desk_contract_bound(book, contract, now_ms):
            bound[contract["allocation_id"]] = ref
    for worker in workers:
        contract = contracts.pop(worker["strategy_id"])
        bound[contract["allocation_id"]] = contract["contract_id"]
    return bound


def _committed(cash, cap):
    allocated = cash(cap["allocated_principal"])
    if allocated != sum(cash(value) for value in cap["task_committed"].values()):
        raise ValueError("UNVERIFIED_SCOPE")
    return allocated


def _allocation_capacity(cash, cap, balance, shared_bounds, eligible, funded, limit_disabled):
    """New allocations only. Each Task shares one ceiling across all its recipients."""
    grant = cap["grant"]
    rules = grant["task_limits"]
    if (funded.keys() != rules.keys() or not isinstance(cap.get("task_remaining"), dict)
            or cap["task_remaining"].keys() != rules.keys() or balance["financial_revision"] < 0):
        return {}
    with localcontext() as context:
        context.prec = 40
        if not limit_disabled:
            if cash(cap["remaining_principal"]) != cash(grant["principal_limit"]) - _committed(cash, cap):
                return {}
        committed = {task: Decimal(0) for task in rules}
        for row in cap["allocations"]:
            if (type(row.get("financial_revision")) is not int
                    or row["financial_revision"] != balance["financial_revision"]):
                return {}
            committed[row["task_id"]] += cash(row["principal"])
        headroom = {}
        for task, rule in rules.items():
            used = committed[task]
            left = cash(cap["task_remaining"][task])
            if (used != cash(cap["task_committed"].get(task, "0"))
                    or left != cash(rule["max_principal"]) - used):
                return {}
            headroom[task] = left
        shared = min(map(cash, shared_bounds))
        total = min(shared, sum((headroom[task] for task in eligible), Decimal(0)))
        return dict(aggregate_allocatable=format(total, "f") if total else "0",
                    allocatable_by_task={task: format(min(shared, headroom[task]), "f") for task in eligible})


def _desk_actions(ctx, view, cap, balance, clear):
    cli = ctx["cli"]
    controlled = ctx["svc"]["mode"] == "LIVE_CONTROLLED"
    grant = cap["grant"]
    source = grant["principal_source"]
    owners = source["strategies_by_task"]
    used = {row["strategy_id"] for row in cap["allocations"]}
    targets = {task: set(ids) - used for task, ids in owners.items()}
    actions = view["allowed_actions"]
    prediction = source.get("product") == "PREDICTION_CLAIM"
    if prediction and not _prediction_funding_verified(ctx, balance):
        # A wallet difference needs attribution. Revocation moves no cash.
        if not grant["revoked"]:
            actions.append("revoke")
        view["blocked_reasons"].append("RECONCILE_REQUIRED")
        return
    active = not cap["grant_expired"] and cli._desk_current(grant, ctx["now_ms"])
    limit_disabled = cli._desk_off(grant["principal_limit"])
    if not grant["revoked"]:
        # A disabled total allows only a reviewed extension of an active term.
        from funding_actions import extension_proof
        extend = active and extension_proof(cli, ctx["status"]) is not None
        if (clear and not cli._desk_off(grant["expires_at_ms"]) and grant["grant_generation"] < 2**63 - 1
                and (not limit_disabled or extend)):
            actions.append("renew")
            if extend:
                view["grant"]["extension_available"] = True
        actions.append("revoke")
    if controlled and active and clear:
        # No allocation_id here. The operator can check a plan, never start it.
        if any(targets.values()):
            actions.append("contract_check")
    if not active:
        view["blocked_reasons"].append("GRANT_INACTIVE")
    if (balance.get("funding_evidence_ready") is not active
            or balance.get("exit_evidence_ready", False) is not (not active)
            or type(balance.get("financial_revision")) is not int
            or cap.get("pending_return_principal") != "0"):
        view["blocked_reasons"].append("RECONCILE_REQUIRED")
        return
    draw = balance.get("funding_limit") if prediction else balance.get("free")
    if limit_disabled:
        try:
            # A disabled Grant total leaves the account ceiling and losses in force.
            with localcontext() as context:
                context.prec = 40
                account = cli.decimal_cash(ctx["svc"]["capital"]["cap"])
                remaining = format(max(Decimal(0), account - _committed(cli.decimal_cash, cap)), "f")
        except (KeyError, ValueError, TypeError):
            # Preserve independently evidenced returns even if draws cannot be calculated.
            remaining = None
            view["blocked_reasons"].append("RECONCILE_REQUIRED")
    else:
        remaining = cap["remaining_principal"]
    shared_bounds = (balance.get("free"), draw, remaining)
    available = active and clear and all(map(_positive, shared_bounds))

    def task_capacity(task):
        bounds = shared_bounds + (cap["task_remaining"][task], grant["task_limits"][task]["max_principal"])
        return min(bounds, key=cli.decimal_cash)

    eligible = []
    funded = {}
    for task, rule in grant["task_limits"].items():
        try:
            known = funded[task] = cli._desk_task_funded(cap, task)
        except (KeyError, ValueError, TypeError):
            view["blocked_reasons"].append("RECONCILE_REQUIRED")
            continue
        if (available and targets[task] and _positive(cap["task_remaining"].get(task))
                and (not known or (rule["allow_additional_principal"] and task in source["rotation_tasks"]))):
            eligible.append(task)
    if eligible:
        actions.append("allocate")
        view["allocation_targets"] = {sid: task for task in eligible for sid in sorted(targets[task])}
    if len(eligible) == 1:
        # The one eligible task has a single ceiling across all its approved
        # strategies. Select an existing bound. Never infer cash from positions.
        view["allocatable"] = task_capacity(eligible[0])
    if active and clear and remaining is not None:
        try:
            view.update(_allocation_capacity(cli.decimal_cash, cap, balance, shared_bounds, eligible, funded,
                                             limit_disabled))
        except (KeyError, TypeError, ValueError):
            # Missing totals must not change any existing action or return path.
            pass
    # Same-task destinations include previously funded books, even when the
    # Manual draw limit is exhausted. A transfer does not increase that limit.
    destinations = {task: set(ids) for task, ids in targets.items()}
    for book, row in zip(view["books"], cap["allocations"]):
        task = row["task_id"]
        options = book["allowed_actions"]
        if "contract" in book:
            if "account_task_v1" not in book:
                book["blocked_reasons"].append("CONTRACT_BOUND")
            continue
        if (task not in funded or row.get("financial_revision") != balance["financial_revision"]
                or row.get("financial_view_unavailable_reason") or row["revolving"].get("deficit") != "0"):
            book["blocked_reasons"].append("RECONCILE_REQUIRED")
            continue
        if controlled and grant["revoked"] and source["product"] == "SPOT":
            try:
                position = cli.desk_exit_position_available(ctx["svc"], ctx["status"], row["allocation_id"])
            except (KeyError, TypeError, ValueError):
                pass  # Missing inventory never changes flat-cash eligibility.
            else:
                book["exit_position"] = position
                options.append("exit_position")
        # An account-backed attribution book has no principal to add or return.
        if "account_task_v1" in book:
            continue
        initial = not funded[task] and row.get("first_inventory_funding") is True
        flat = row.get("deployed_capital") == "0" and _amount(row.get("net_realized_profit")) is not None
        if not initial and not flat:
            if "exit_position" not in options:
                book["blocked_reasons"].append("RECONCILE_REQUIRED")
            continue
        try:
            limit = cli._desk_return_limit(cap, task, row) if flat else None
        except (KeyError, ValueError, TypeError):
            book["blocked_reasons"].append("RECONCILE_REQUIRED")
            continue
        increase = clear and _strategy_clear(book)
        if active and increase:
            if (available and (initial or row.get("allow_additional_principal") is True
                               and grant["task_limits"][task]["allow_additional_principal"] is True)
                    and _positive(book.get("task_remaining"))):
                book["top_up_limit"] = task_capacity(task)
                options.append("add")
        if limit is None:
            continue
        book["returnable"] = format(limit, "f")
        if limit > 0:
            options.append("return" if active else "exit")
        if (active and increase and book["allow_additional_principal"] is True
                and grant["task_limits"][task]["allow_additional_principal"]):
            destinations[task].add(book["strategy_id"])
    for task, ids in destinations.items():
        view["grant"]["groups"][task]["targets"] = sorted(ids)
    for book in view["books"]:
        task = book["task_id"]
        can_move = len(destinations[task]) > int(book["strategy_id"] in destinations[task])
        if (active and clear and "return" in book["allowed_actions"] and _strategy_clear(book)
                and task in source["rotation_tasks"] and can_move):
            book["allowed_actions"].append("split")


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
    if live:
        limit = _amount(_object(svc.get("capital")).get("cap"))
        if limit and limit != cli.PERSONAL_UNBOUNDED:
            view["account_limit"] = limit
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
        limit_disabled = cli._desk_off(grant["principal_limit"])
        deadline_disabled = cli._desk_off(grant["expires_at_ms"])
        # A task capability reply omits the owner grant. Never use its rows as an account.
        if ("task_id" in cap or cap.get("truncated", False) is not False or status.get("truncated", False) is not False
                or grant.get("principal") != ctx["principal"]
                or not limit_disabled and not _positive(grant["principal_limit"])
                or not deadline_disabled and (type(grant["expires_at_ms"]) is not int
                                               or not 0 < grant["expires_at_ms"] < 2**63)
                or limit_disabled != cli._desk_off(cap.get("remaining_principal"))
                or type(grant["revoked"]) is not bool
                or not isinstance(grant["grant_id"], str)
                or not isinstance(cap["allocations"], list)):
            raise ValueError("UNVERIFIED_SCOPE")
        if (limit_disabled or deadline_disabled) and (not live or not cli._desk_limit_scope(source)):
            raise ValueError("UNVERIFIED_SCOPE")
        if live:
            if grant["credential_binding"] != cli._desk_binding(svc, status):
                raise ValueError("UNVERIFIED_SCOPE")
            if not limit_disabled:
                cli.decimal_cash(cap["remaining_principal"])
            cli._desk_check_terms(svc, source, grant)
        if cap.get("projection") != "DURABLE" or cap.get("pending", True) is not None:
            view.update(stage="PENDING", blocked_reasons=["PENDING_JOURNAL"],
                        in_transit=_amount(cap.get("pending_return_principal")))
            return
        if live:
            cli._confirmed_desk_grant(status, grant["credential_binding"],
                                      exit_at_ms=ctx["now_ms"] if grant["revoked"] else None)
            if type(cap["grant_expired"]) is not bool:
                raise ValueError("UNVERIFIED_SCOPE")
            contracts = _contracts(cli, cap, status["workers"], ctx["now_ms"])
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
        if (balance["funding_evidence_ready"] is not True or balance.get("exit_evidence_ready") is not False
                or source["product"] == "PREDICTION_CLAIM" and not _prediction_funding_verified(ctx, balance)):
            view["blocked_reasons"].append("RECONCILE_REQUIRED")
            return

    limits, clear = (None, False) if unavailable else _read_risk(ctx, view)
    if personal and (limits is None or "configured" not in view["risk"]
                     or view["risk"]["restricted"] is None or view["risk"]["latched"] is None
                     or time.monotonic_ns() >= ctx["watch_deadline"]):
        raise ValueError("UNVERIFIED_SCOPE")
    actions = view["allowed_actions"]
    owner_risk = ("risk_set", "risk_disable", "risk_resume")
    risk_verified = (live and limits is not None and "configured" in view["risk"]
                     and (view["risk"]["fresh"] is True or not view["risk"]["configured"] and view["risk"]["fresh"] is None)
                     and all(view["risk"][key] is not None for key in ("restricted", "latched")))
    if risk_verified:
        manual = limits.get("strategy:desk-tickets")
        view["manual_risk"] = dict(_risk(_object(manual)), configured=manual is not None)
        actions.extend(owner_risk)
    if not live:
        actions.extend(action for action in _ids(ctx.get("paper_actions"))
                       if action in ("paper_recovery", "paper_once"))
        view.update(contracts=_ids(ctx.get("contracts")), approvals=_ids(ctx.get("approvals")))
    if not grant:
        if live and clear:
            actions.append("authorize")
            if cli._desk_limit_scope(source):
                view["grant_switches_available"] = True
    else:
        view["grant"] = dict(grant_id=grant["grant_id"], grant_generation=str(grant["grant_generation"]),
                             principal_limit_disabled=limit_disabled, deadline_disabled=deadline_disabled,
                             revoked=grant["revoked"])
        if not deadline_disabled:
            view["grant"]["expires_at_ms"] = grant["expires_at_ms"]
        if not limit_disabled:
            view["grant"].update(principal_limit=grant["principal_limit"],
                                 remaining=_amount(cap.get("remaining_principal")))
        view["tasks"] = list(grant["task_limits"])
        if live:
            names = grant["principal_source"]
            limits_match = not limit_disabled and len(view["tasks"]) == 1 and cli.decimal_cash(
                grant["task_limits"][view["tasks"][0]]["max_principal"]) == cli.decimal_cash(grant["principal_limit"])
            expired = cap["grant_expired"] or (not deadline_disabled and ctx["now_ms"] >= grant["expires_at_ms"])
            view["grant"].update(committed=_amount(cap.get("allocated_principal")), shared_budget=limits_match,
                                 expired=expired,
                                 instruments=grant["instruments"],
                                 groups={task: dict(strategies=names["strategies_by_task"][task],
                                                    allow_rotation=task in names["rotation_tasks"],
                                                    allow_additional_principal=rule["allow_additional_principal"],
                                                    committed=_amount(cap["task_committed"].get(task, "0")),
                                                    max_principal=rule["max_principal"],
                                                    **({"max_cumulative_notional": rule["max_cumulative_notional"]}
                                                       if "max_cumulative_notional" in rule else {}))
                                         for task, rule in grant["task_limits"].items()})
        else:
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
            if (risk_verified and row["strategy_id"] != "desk-tickets"
                    and (not personal or type(row.get("financial_revision")) is int
                         and row["financial_revision"] == cap["source_balance"].get("financial_revision"))):
                book["allowed_actions"].extend(owner_risk)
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
    # A verified inactive grant intentionally has no new draw capacity.
    # Keep reconciliation and missing totals separate from this status.
    if (view["allocatable"] is None and "aggregate_allocatable" not in view
            and not ("GRANT_INACTIVE" in view["blocked_reasons"]
                     and (view["grant"]["revoked"] or view["grant"].get("expired")))):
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
            view = ctx["fallback"]
        else:
            return dict(empty, books=[], strategies=[], tasks=[], allowed_actions=[],
                        blocked_reasons=["UNVERIFIED_SCOPE"], missing_evidence=[])
    # The risk query can consume the remaining watch lease, including when
    # it times out. Never publish an expired snapshot via the fallback path.
    if "account_snapshot" in ctx.get("personal", {}) and time.monotonic_ns() >= ctx["watch_deadline"]:
        ctx["personal"]["account_snapshot"] = account_snapshot(ctx["svc"]["quote"])
        return ctx["fallback"]
    if "fallback" in ctx and "CAPITAL_UNAVAILABLE" in view["blocked_reasons"]:
        return ctx["fallback"]
    # Use the same owner observation as Settings. Never add per-book
    # capacities or mix the watch cut with a later capital posting.
    read = _object(ctx.get("local_read"))
    cash = _object(read.get("cash"))
    until = read.get("expires_at_ms")
    available = _amount(cash.get("available"))
    revision = cash.get("financial_revision")
    if (read.get("trusted") is True and type(read.get("finished")) is int
            and read["finished"] == read.get("matched")
            and type(until) is int and until > time.time_ns() // 1_000_000
            and time.monotonic_ns() < ctx.get("watch_deadline", 0)
            and type(revision) is int and revision >= 0 and str(revision) == view.get("revision")
            and cash.get("asset") == view.get("asset") and view.get("asset")
            and available is not None and not available.startswith("-")):
        view.update(account_available=available, account_available_until_ms=until, account_cash=cash)
    return view
