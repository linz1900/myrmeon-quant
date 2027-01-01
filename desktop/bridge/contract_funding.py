from copy import copy
from functools import partial
from hashlib import sha256
import json
import time

import funding_bridge as funding
import funding_view


def attach(args, bridge, cli, identity, amount):
    args.initial_amount = amount
    args.initial_flow = partial(_flow, bridge, cli, identity, amount)


def _digest(binding, book):
    return sha256(json.dumps([binding, book], sort_keys=True).encode()).hexdigest()


def activation_record(cli, folder, identity, original, binding):
    activation = cli.document(folder / (identity + ".activation.json"))
    book = activation["book"]
    if (activation["review_sha256"] != _digest(binding, book)
            or book["strategy"] != original["strategy"]
            or book["funding"]["allocation_id"] != original["funding"]["allocation_id"]
            or book["funding"]["grant_sha256"] != original["funding"]["grant_sha256"]
            or any(book["funding"].get(key) != original["funding"].get(key)
                   for key in ("account_task_v1", "shared_quote_v1", "config_digest"))):
        raise ValueError("Activation differs from the confirmed allocation")
    return book, activation["review_sha256"]


def _replacement_impact(cli, status, owner, now_ms):
    """Identify contracts that Core will close when replacing this grant."""
    try:
        grant = cli._confirmed_desk_grant(status, owner)
        cap = status["capital"]
        if (cap["pending"] is not None or type(cap["grant_expired"]) is not bool
                or not isinstance(cap["allocations"], list) or "task_id" in cap
                or any(row.get("truncated", False) is not False for row in (cap, status))):
            raise ValueError
        # Use the Funding view's ownership and generation checks. Its set of
        # busy books includes Workers and excludes some unclosed contracts.
        funding_view._contracts(cli, cap, status["workers"], now_ms)
        books = {row["allocation_id"]: row for row in cap["allocations"]}
        if len(books) != len(cap["allocations"]):
            raise ValueError
        affected = []
        for row in cap["contracts"]:
            book = books[row["allocation_id"]]
            # Core's retire_grant_contracts uses durable closure, even if the
            # wall clock has passed the deadline or the Worker is absent.
            if book["revolving"]["closed_contract_generation"] < row["generation"]:
                if cap["grant_expired"] or row["grant_generation"] != grant["grant_generation"]:
                    raise ValueError
                cli._desk_id(row["strategy_id"])
                cli._desk_label(row["contract_id"])
                affected.append({k: row[k] for k in ("strategy_id", "allocation_id", "contract_id",
                                                     "generation", "expires_at_ms")})
        return dict(grant_sha256=cli._desk_digest(grant), generation=grant["grant_generation"],
                    expired=cap["grant_expired"], contracts=sorted(affected, key=lambda r: r["strategy_id"]))
    except (KeyError, TypeError, ValueError, AttributeError):
        raise ValueError("无法核实原合同，请刷新。 / Refresh to verify the affected contracts.") from None


def _replacement_renewal(cli, ctx, grant, impact, data):
    first = funding._preview(dict(ctx, takeover_impact=impact), data)
    plan = funding._review(ctx, first["review_id"])["plan"]["request"]
    if (plan["action"] != "AUTHORIZE" or plan["grant_id"] != grant["grant_id"]
            or plan["grant_generation"] <= impact["generation"]):
        raise ValueError("Expected a replacement grant")
    first.update(replacement=impact, added_strategy=data.get("strategy_id"))
    grant = {k: v for k, v in plan.items() if k not in ("action", "command_id", "reviewed_replacement_digest")}
    grant.update(principal="private-operator", credential_binding=ctx["owner"]["binding"], revoked=False)
    return grant, first


def _extension_sources_idle(cli, ctx, allocation):
    status = ctx["status"]
    cap = status["capital"]
    busy = funding_view._contracts(cli, cap, status["workers"], ctx["now_ms"])
    participants = {allocation["strategy_id"], *(row["source_strategy"] for row in allocation["sources"])}
    return not any(book["strategy_id"] in participants and book["allocation_id"] in busy
                   for book in cap["allocations"])


def _position_renewal(cli, ctx, grant, impact, data):
    if impact["expired"]:
        return _replacement_renewal(cli, ctx, grant, impact, data)
    if not _extension_sources_idle(cli, ctx, ctx["position_allocation"]):
        raise ValueError("请先核对仍在运行的划拨账户。 / Review active source and destination contracts first.")
    first = funding._preview(ctx, data)
    plan = funding._review(ctx, first["review_id"])["plan"]["request"]
    if (plan["action"] != "EXTEND_GRANT" or plan["grant_id"] != grant["grant_id"]
            or plan["grant_generation"] != impact["generation"]
            or plan["previous_expires_at_ms"] != grant["expires_at_ms"]
            or str(plan["expires_at_ms"]) != data["expires_at_ms"]):
        raise ValueError("Expected a deadline extension")
    # The combined review pins the financial inputs separately. They never
    # enter the owner's standalone authorization digest.
    first["extension"] = impact
    return dict(grant, expires_at_ms=plan["expires_at_ms"]), first


def _positions(cli, ctx, lane, intent, status, strategy, instrument, identity, owner, expiry):
    rows = cli._position_transfer_terms(intent["position_transfer"])["sources"]
    grant = cli._confirmed_desk_grant(status, owner)
    cap = status["capital"]
    groups = grant["principal_source"]["strategies_by_task"]
    books = {b["strategy_id"]: b for b in cap["allocations"]}
    current = cli._desk_control(lane, dict(action="STATUS", inventory_instrument=instrument))
    inv = current.get("inventory", {})
    revision = cap["source_balance"]["financial_revision"]
    if (inv.get("instrument") != instrument or inv.get("financial_revision") != revision
            or instrument not in grant["instruments"]):
        raise ValueError("Refresh the position for this market.")
    sources = []
    tasks = {k for k, ids in groups.items() if strategy in ids}
    for row in rows:
        source = row["source"]
        if source == strategy or source != "desk-tickets" and source not in books:
            raise ValueError("Select a different source book on this account.")
        if cli.decimal_cash(inv["free_by_strategy"].get(source, "0")) < cli.decimal_cash(row["quantity"]):
            raise ValueError(f"Insufficient free inventory in {source}.")
        if source in books:
            tasks.add(books[source]["task_id"])
        sources.append(dict(source_strategy=source, quantity=row["quantity"]))
    if not tasks:
        tasks.update(groups)
    if len(tasks) != 1:
        raise ValueError("Select sources within one authorized task.")
    task, = tasks
    dest = books.get(strategy, {})
    allocation = dict(action="transfer_position", task_id=task, strategy_id=strategy, instrument=instrument,
                      allocation_id=dest.get("allocation_id", "book-" + identity), asset=inv["asset"],
                      sources=sources, financial_revision=str(revision))
    if not cap["grant_expired"] and strategy not in groups[task]:
        raise ValueError("Strategy outside the active grant.")
    if (type(grant.get("expires_at_ms")) is not int or not isinstance(grant.get("principal_limit"), str)):
        raise ValueError("Position transfer requires a finite reviewed Grant")
    if cap["grant_expired"] or expiry > grant["expires_at_ms"]:
        impact = _replacement_impact(cli, ctx["status"], owner, ctx["now_ms"])
        if (impact != _replacement_impact(cli, status, owner, ctx["now_ms"])
                or ctx["status"]["capital"]["source_balance"]["financial_revision"] != revision):
            raise ValueError("授权或合同已变更，请刷新。 / Grant or contracts changed. Refresh the review.")
        data = dict(action="renew", expires_at_ms=str(expiry))
        if strategy not in groups[task]:
            data.update(task_id=task, strategy_id=strategy)
        grant, first = _position_renewal(cli, dict(ctx, position_allocation=allocation), grant, impact, data)
    else:
        first = funding._preview(ctx, allocation)
    return grant, allocation, first


def _attempted_transfer(ctx, first, allocation, transfer):
    """Only observe an existing attempt, even after an older authorization."""
    identity = transfer["review_id"]
    review = funding._review(ctx, identity)
    attempt = funding._folder(ctx) / (identity + ".attempt.json")
    digest = funding._digest(review)
    grant = funding._review(ctx, first["review_id"])["plan"]["request"]
    request = review["plan"]["request"]
    revision = request.get("financial_revision")
    if (digest != transfer["digest"] or request.get("command_id") != identity or request.get("action") != "TRANSFER_POSITION"
            or any(request.get(k) != grant[k] for k in ("grant_id", "grant_generation"))
            or type(revision) is not int or not 0 <= revision < 2**63
            or review["input"] != dict(allocation, financial_revision=str(revision))):
        raise ValueError("Transfer attempt differs from confirmation")
    if not attempt.exists():
        return None
    # The attempt may be torn. Only STATUS can recover the exact original
    # command after the durable review and its inputs have been checked.
    return funding._status(ctx, identity) or {"stage": "UNKNOWN"}


def _retire_transfer_preview(ctx, transfer):
    """Compete for the same exclusive file used by confirmation before a write."""
    path = funding._folder(ctx) / (transfer["review_id"] + ".attempt.json")
    try:
        funding._record(path, dict(digest=transfer["digest"], not_sent=True))
    except FileExistsError:
        # Another process won. Only original-ID observation can settle its attempt.
        return False
    return True


def _renewal_revision(ctx, first, allocation):
    """Require the exact authorization or extension receipt before transferring inventory."""
    review = funding._review(ctx, first["review_id"])
    request = review["plan"]["request"]
    extension = "extension" in first
    if (funding._digest(review) != first["digest"]
            or request["action"] != ("EXTEND_GRANT" if extension else "AUTHORIZE")
            or request["command_id"] != first["review_id"]
            or (not extension and review["changes"].get("financial_revision") != allocation["financial_revision"])):
        return None
    try:
        reply = funding._lookup(ctx, review)
        if not isinstance(reply, dict) or funding._result(review, reply)["stage"] != "DURABLE":
            return None
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        # A cached DURABLE status alone cannot attribute any balance movement.
        return None
    receipt = reply["receipt"]
    effect = receipt.get("effect")
    if receipt.get("command_id") != first["review_id"] or not isinstance(effect, dict):
        return None
    before, after = effect.get("financial_revision_before"), effect.get("financial_revision_after")
    if (type(before) is not int or type(after) is not int or not 0 <= before <= after < 2**63
            or str(before) != allocation["financial_revision"]
            or extension and (after <= before or effect.get("grant_extension") != request)):
        return None
    balance = (ctx["status"].get("capital") or {}).get("source_balance") or {}
    current = balance.get("financial_revision")
    if type(current) is not int or current != after:
        return None
    return after


def _account_limit(cli, svc, balance):
    # A personal wallet can have a placeholder ceiling. Never turn it into
    # unlimited authority or treat a pending balance as spendable.
    if (balance["funding_evidence_ready"] is not True or balance["book"] != "desk-tickets"
            or balance["asset"] != svc["quote"]):
        raise ValueError("Verified account balance required")
    limits = [balance["free"], svc["capital"]["cap"]]
    if "funding_limit" in balance or svc["domain"]["product"] == "PREDICTION_CLAIM":
        if "funding_limit" not in balance:
            raise ValueError("Verified venue limit required")
        limits.append(balance["funding_limit"])
    limit = min(map(cli.decimal_cash, limits))
    if not 0 < limit < cli.decimal_cash(cli.PERSONAL_UNBOUNDED):
        raise ValueError("请先核对可用余额和授权上限。 / Check available funds and grant limits first.")
    return format(limit.normalize(), "f")


def _flow(bridge, cli, identity, amount, args, lane, svc, intent, request, expires, status, owner, binding, task=None):
    folder = args.input.parent
    pointer = folder / ("pending-" + binding + ".json")
    if not args.confirm and pointer.exists():
        prior = cli.document(pointer)
        if not (folder / (prior["id"] + ".result.json")).exists():
            return dict(prior, status="FUNDING_PENDING", funding_pending=True,
                        desk_activation=True, initial_funding=True)
        pointer.unlink()
    positions = intent.get("position_transfer") is not None
    if positions and (amount is not None or status.get("status") == "UNBOUND"):
        raise ValueError("Position transfer requires an existing grant and no initial cash allocation.")
    if not positions and not args.confirm and task is None and status.get("status") != "UNBOUND":
        return None

    def context():
        ctx = funding._resolve(bridge, "live", svc["domain"]["account"])
        if args.confirm and "personal_view" in ctx and "lane" not in ctx:
            return None
        if (ctx.get("lane") != lane or ctx["svc"] != svc or ctx["owner"]["binding"] != owner):
            raise ValueError("Account unavailable or changed")
        return ctx

    strategy = request["manifest"]["strategy_id"]
    instrument = request.get("execution_scope", svc["domain"])["instrument"]
    zh = args.language == "zh"
    if not args.confirm:
        balance = (status.get("capital") or status)["source_balance"]
        account_task, legacy_shared = None, False
        if positions:
            dest, previous = cli._desk_strategy_rows(status["capital"], strategy)
            if dest:
                account_task, legacy_shared = cli._desk_book_mode(dest[0], previous)
            grant, allocation, first = _positions(cli, context(), lane, intent, status, strategy,
                                                   instrument, identity, owner, expires // 1000000)
            amount = "0"
        else:
            account = amount is None
            if account and task is not None:
                # The existing grant already names the strategy. Preflight the
                # activation directly, with no intervening capital operation.
                return None
            if account:
                limit = _account_limit(cli, svc, balance)
                amount = "0"
            else:
                limit = amount
            if cli.decimal_cash(amount) > cli.decimal_cash(balance["free"]):
                raise ValueError("Manual 可用资金不足 / Insufficient available funds in Manual")
            ctx = context()
            allocation = dict(action="allocate", allocation_id="book-" + identity, task_id=task or "task-" + identity,
                              strategy_id=strategy, amount=amount, allow_additional_principal=False)
            if task is None:
                if account and ctx["status"].get("source_balance") != balance:
                    raise ValueError("Account balance changed. Refresh the review.")
                data = dict(action="authorize", grant_id="grant-" + identity, max_principal=limit,
                            task_id=allocation["task_id"], task_limit=limit, strategy_ids=[strategy],
                            allow_rotation=False, allow_additional_principal=False, expires_at_ms=str(expires // 1000000))
                if instrument != svc["domain"]["instrument"]:
                    data["instrument"] = instrument
                first = funding._preview(ctx, data)
                plan = funding._review(ctx, first["review_id"])["plan"]["request"]
                grant = {k:v for k,v in plan.items() if k not in ("action", "command_id")}
                grant.update(principal="private-operator", credential_binding=owner, revoked=False)
                if account:
                    allocation = dict(action="account", task_id=allocation["task_id"], strategy_id=strategy,
                                      allocation_id=cli._account_book_id(owner, grant, allocation["task_id"], strategy))
            else:
                grant = cli._confirmed_desk_grant(status, owner)
                if grant != cli._confirmed_desk_grant(ctx["status"], owner):
                    raise ValueError("Authorization changed")
                first = funding._preview(ctx, allocation)
        ref = "desk-" + identity
        payload = dict(grant_id=grant["grant_id"], grant_generation=grant["grant_generation"],
                       command_id=ref, contract_id=ref, generation=1, allocation_id=allocation["allocation_id"],
                       kind="CONTINUOUS", expires_at_ms=expires // 1000000, strategy_request=request)
        if positions:
            payload["position_transfer"] = intent["position_transfer"]
        if "wind_down" in intent:
            payload["wind_down"] = intent["wind_down"]
        if "restart_policy_v1" in intent:
            payload["restart_policy_v1"] = intent["restart_policy_v1"]
        if allocation["action"] == "account":
            account_task = allocation["task_id"]
        exact = cli.capital_contract(payload, svc["mode"], desk_limits=dict(max_order=intent["max_order"]),
                                     account_task=account_task, legacy_shared=legacy_shared)
        terms = dict(action="DESK_INITIAL", grant_sha256=cli._desk_digest(grant), owner=owner,
                     allocation_id=allocation["allocation_id"], allocation=allocation, first=first)
        if legacy_shared:
            terms.update(shared_quote_v1="ACCOUNT_FREE")
        if account_task is not None:
            terms.update(account_task_v1=account_task, config_digest=exact["contract"]["config_digest"])
            if not positions:
                terms["balance_sha256"] = cli._desk_digest(balance)
        book = dict(contract=ref, strategy=strategy, funding=terms)
        lines = [f"{svc['domain']['account']} · {instrument} · {strategy}",
                 ("本次从 Manual 划拨 " if zh else "Transfer from Manual: ") + amount + " " + svc["quote"],
                 ("单笔上限 " if zh else "Order cap: ") + intent["max_order"] + " " + svc["quote"],
                 ("合同截止 " if zh else "Expires: ") + intent["expires_at"]]
        if positions:
            lines[1] = ("持仓划拨 · 新增现金 0" if zh else "Transfer positions · No additional cash")
            lines.extend(f"{r['source_strategy']} → {strategy} · {r['quantity']} {allocation['asset']}"
                         for r in allocation["sources"])
            if "extension" in first:
                lines.append(("延长授权 " if zh else "Extend grant ") + f"{grant['grant_id']} · {grant['grant_generation']}")
                lines.append("服务确认后，授权将延长至本合同截止时间，资金限额不变。" if zh else
                             "Once the service confirms the extension, the grant runs until this contract's deadline. Funding limits stay unchanged.")
                lines.append("原合同各自的截止时间不变。" if zh else "Existing contracts keep their own deadlines.")
                lines.append("划拨失败不会撤销已确认的延期。" if zh else
                             "A failed transfer will not undo a confirmed extension.")
            elif first["action"] == "renew":
                impact = first["replacement"]
                change = f"{grant['grant_id']} · {impact['generation']} → {grant['grant_generation']}"
                lines.append(("替换授权 " if zh else "Replace grant ") + change)
                lines.append("新授权期限至合同截止时间，原资金限额不变。" if zh else
                             "The new grant expires with this contract. Funding limits stay unchanged.")
                if first["added_strategy"]:
                    lines.append(f"任务 {allocation['task_id']} 新增策略 {strategy}" if zh else
                                 f"Add strategy {strategy} to task {allocation['task_id']}.")
                count = len(impact["contracts"])
                lines.append(f"划拨前将关闭的合同数为 {count}。" if zh else
                             f"The replacement will retire {count} contract{'s' if count != 1 else ''} before transfer.")
                for row in impact["contracts"]:
                    lines.append(f"{row['strategy_id']} · {row['contract_id']} · "
                                 + ("合同代次 " if zh else "generation ") + str(row["generation"]))
                lines.append("划拨失败也不会撤销授权替换或恢复合同。" if zh else
                             "A failed transfer will not undo the replacement or reopen retired contracts.")
        elif account_task is not None:
            lines[1] = "资金来源 · 账户可用余额" if zh else "Funding source · Available account balance"
            lines.append((f"仅授权本策略，授权和任务上限均为 {limit} {svc['quote']}，不预划本金，按订单预占。" if zh else
                          f"Authorize only this strategy. Grant and task cap {limit} {svc['quote']}. "
                          "Reserve per order without prefunding."))
            lines.append(("后续策略可在各自的合同中确认加入本任务，共用现有额度和期限。" if zh else
                          "You can add another strategy when confirming its own contract. "
                          "It shares this task’s limits and grant expiry."))
            lines.append(("激活失败不会撤销已确认的授权。" if zh else
                          "A failed activation leaves the confirmed grant in place."))
            lines.append(cli.ticket_risk_summary(svc, zh).strip())
            lines.append("Config SHA-256 " + terms["config_digest"])
        elif task is None:
            lines.append("仅授权此策略使用本次划拨金额，不自动追加。" if zh else
                         "Funding is limited to this strategy and this transfer. No automatic top-ups.")
        lines.append(cli._continuous_permissions(intent, zh, shared_cash=account_task is not None or legacy_shared))
        if "fee_upper_bps" in intent:
            lines.append(("合同费率上限 " if zh else "Contract fee limit ") + str(intent["fee_upper_bps"]) + " bps")
        if "market" in intent:
            lines.append(f"{intent['outcome']} · {intent['asset_id']}")
        if "wind_down" in intent:
            lines.append(json.dumps(intent["wind_down"], sort_keys=True))
        return dict(status="REVIEW_REQUIRED", strategy=strategy, lane=str(lane), book=book,
                    review_sha256=_digest(binding, book), summary="\n".join(lines))

    book = args.reviewed_book
    terms = book["funding"]
    if (args.confirm != _digest(binding, book) or terms["owner"] != owner
            or book["contract"] != "desk-" + identity or book["strategy"] != strategy):
        raise ValueError("Confirmed funding changed")
    account_opening = terms["allocation"]["action"] == "account"
    pending = dict(id=identity, review_sha256=args.confirm,
                   summary=("正在核对原划拨和激活记录" if zh else "Checking the original transfer and activation")
                   + " · " + strategy + " · " + terms["allocation"].get("amount", "0") + " " + svc["quote"])
    if account_opening:
        pending.update(summary=("正在核对原授权和激活记录" if zh else "Checking the original grant and activation")
                       + " · " + strategy, account_funded=True)
    if pointer.exists():
        if cli.document(pointer) != pending:
            raise ValueError("Another confirmation is pending")
    else:
        funding._record(pointer, pending)
    marker = folder / (identity + ".submitted.json")
    if not marker.exists():
        args.begin_submission()
    if cli.document(marker)["review_sha256"] != args.confirm:
        raise ValueError("Original confirmation changed")
    waiting = dict(status="FUNDING_PENDING")
    first = terms["first"]
    done = folder / (identity + ".result.json")
    if done.exists():
        return cli.document(done)
    ctx = context()
    if ctx is None:
        return waiting
    if (account_opening and not (funding._folder(ctx) / (first["review_id"] + ".attempt.json")).exists()
            and (ctx["status"].get("status") != "UNBOUND"
                 or cli._desk_digest(ctx["status"].get("source_balance")) != terms["balance_sha256"])):
        return _outcome("STALE")
    if (positions and first["action"] == "renew"
            and not (funding._folder(ctx) / (first["review_id"] + ".attempt.json")).exists()):
        try:
            current = _replacement_impact(cli, ctx["status"], owner, ctx["now_ms"])
            if "extension" in first:
                revision = ctx["status"]["capital"]["source_balance"]["financial_revision"]
                if (type(revision) is not int or str(revision) != terms["allocation"]["financial_revision"]
                        or not _extension_sources_idle(cli, ctx, terms["allocation"])):
                    current = None
        except (ValueError, KeyError, TypeError, AttributeError):
            current = None
        if current is None or current != first.get("extension", first.get("replacement")):
            return dict(status="POSITION_RENEWAL_STALE", renewal_id=first["review_id"],
                        activation_requested=False, order_sent=False)
        if "extension" not in first:
            ctx = dict(ctx, takeover_impact=current)
    reply = funding._confirm(ctx, first["review_id"], first["digest"])
    stage = reply["stage"]
    if positions and first["action"] == "renew" and stage in {"UNKNOWN", "REJECTED", "STALE"}:
        if any((folder / (identity + suffix)).exists() for suffix in (".transfer.json", ".activation.json")):
            return waiting
        reason = {"REJECTED": "REJECTED", "STALE": "STALE", "UNKNOWN": "UNVERIFIED"}[stage]
        if reply.get("message") in {"RENEWAL_TIMEOUT", "RENEWAL_CONFLICT"}:
            reason = reply["message"].removeprefix("RENEWAL_")
        return dict(status="POSITION_RENEWAL_" + reason, renewal_id=first["review_id"],
                    activation_requested=False, order_sent=False)
    if stage != "DURABLE":
        return _transfer_outcome(reply) if first["action"] == "transfer_position" else _outcome(stage)
    if first["action"] in ("authorize", "renew") and not account_opening:
        ctx = context()
        if ctx is None:
            return waiting
        path = folder / (identity + ".transfer.json")
        allocation = terms["allocation"]
        saved = cli.document(path) if positions and path.exists() else None
        observed = _attempted_transfer(ctx, first, allocation, saved) if saved is not None else None
        if positions and observed is None:
            if (folder / (identity + ".activation.json")).exists():
                return waiting
            cap = ctx["status"].get("capital") or {}
            if cap.get("projection") == "AWAITING_JOURNAL":
                return waiting
            revision = _renewal_revision(ctx, first, allocation)
            if revision is None:
                if saved is not None and not _retire_transfer_preview(ctx, saved):
                    return waiting
                return _transfer_outcome(dict(stage="BLOCKED", message="TRANSFER_NOT_SENT"))
            current = cap.get("grant") or {}
            if (cap["source_balance"].get("funding_evidence_ready") is False
                    and current.get("revoked") is False and cap.get("grant_expired") is False
                    and type(current.get("expires_at_ms")) is int and current["expires_at_ms"] > ctx["now_ms"]):
                return waiting
            allocation = dict(allocation, financial_revision=str(revision))
        if observed is None and not path.exists():
            grant = cli._confirmed_desk_grant(ctx["status"], owner)
            if cli._desk_digest(grant) != terms["grant_sha256"] or not positions and any(
                    b["strategy_id"] == strategy for b in ctx["status"]["capital"]["allocations"]):
                return _outcome("STALE")
            funding._record(path, funding._preview(ctx, allocation))
        if observed is not None:
            reply = observed
        else:
            transfer = cli.document(path)
            if funding._review(ctx, transfer["review_id"])["input"] != allocation:
                raise ValueError("Transfer differs from confirmation")
            reply = funding._confirm(ctx, transfer["review_id"], transfer["digest"])
        if reply["stage"] != "DURABLE":
            return _transfer_outcome(reply) if positions else _outcome(reply["stage"])

    child = copy(args)
    del child.initial_flow
    child.confirm = None
    child.require_existing_book = not account_opening
    child.begin_submission = lambda: None
    activation = folder / (identity + ".activation.json")
    if not activation.exists():
        try:
            preview = cli._desk_contract(child, lane, svc, intent, request, expires)
        except cli.DeskFundingPending:
            return waiting
        except ValueError:
            return _outcome("STALE")
        inner = preview["book"]
        reviewed = inner["funding"]
        if (account_opening and inner["generation"] != 1
                or reviewed["allocation_id"] != terms["allocation_id"]
                or reviewed["grant_sha256"] != terms["grant_sha256"]
                or any(reviewed.get(key) != terms.get(key)
                       for key in ("account_task_v1", "shared_quote_v1", "config_digest"))):
            return _outcome("STALE")
        funding._record(activation, dict(book=preview["book"], review_sha256=preview["review_sha256"]))
    inner, digest = activation_record(cli, folder, identity, book, binding)
    child.reviewed_book, child.confirm = inner, digest
    if cli._book_folder(lane, inner["contract"], inner["attempt"]).exists():
        stage = cli.book_status(lane, svc, inner, digest)["stages"]["activate"]
        if stage["status"] != "DURABLE":
            return _outcome(stage["status"])
        return dict(status="CONTRACT_COMMITTED", contract=inner["contract"], receipt=stage["receipt"])
    if inner["preflight"]["expires_at_ms"] <= time.time_ns() // 1000000:
        return _outcome("STALE")
    try:
        return cli._desk_contract(child, lane, svc, intent, request, expires)
    except (cli.BookSubmissionError, cli.DeskFundingPending):
        return waiting
    except ValueError:
        if cli._book_folder(lane, inner["contract"], inner["attempt"]).exists():
            return waiting
        return _outcome("STALE")


def _transfer_outcome(reply):
    if reply["stage"] in {"REJECTED", "STALE", "BLOCKED"}:
        return dict(status="POSITION_TRANSFER_NOT_SENT" if reply.get("message") == "TRANSFER_NOT_SENT"
                    else "POSITION_TRANSFER_REJECTED", activation_requested=False, order_sent=False)
    return _outcome(reply["stage"])


def _outcome(stage):
    if stage in {"BLOCKED", "STALE", "REJECTED"}:
        return dict(status="FUNDING_REVIEW_REQUIRED")
    return dict(status="FUNDING_PENDING")
