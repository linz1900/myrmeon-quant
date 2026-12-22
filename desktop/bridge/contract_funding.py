from copy import copy
from functools import partial
from hashlib import sha256
import json
import time

import funding_bridge as funding


def attach(args, bridge, cli, identity, amount):
    args.initial_flow = partial(_flow, bridge, cli, identity, amount)


def _digest(binding, book):
    return sha256(json.dumps([binding, book], sort_keys=True).encode()).hexdigest()


def activation_record(cli, folder, identity, original, binding):
    activation = cli.document(folder / (identity + ".activation.json"))
    book = activation["book"]
    if (activation["review_sha256"] != _digest(binding, book)
            or book["strategy"] != original["strategy"]
            or book["funding"]["allocation_id"] != original["funding"]["allocation_id"]
            or book["funding"]["grant_sha256"] != original["funding"]["grant_sha256"]):
        raise ValueError("Activation differs from the confirmed allocation")
    return book, activation["review_sha256"]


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
    if cap["grant_expired"] or expiry > grant["expires_at_ms"]:
        data = dict(action="renew", expires_at_ms=str(expiry))
        if strategy not in groups[task]:
            data.update(task_id=task, strategy_id=strategy)
        first = funding._preview(ctx, data)
        plan = funding._review(ctx, first["review_id"])["plan"]["request"]
        grant = {k:v for k,v in plan.items() if k not in ("action","command_id")}
        grant.update(principal="private-operator", credential_binding=owner, revoked=False)
    else:
        first = funding._preview(ctx, allocation)
    return grant, allocation, first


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
        if (ctx.get("lane") != lane or ctx["svc"] != svc or ctx["owner"]["binding"] != owner):
            raise ValueError("Account unavailable or changed")
        return ctx

    strategy = request["manifest"]["strategy_id"]
    instrument = request.get("execution_scope", svc["domain"])["instrument"]
    zh = args.language == "zh"
    if not args.confirm:
        balance = (status.get("capital") or status)["source_balance"]
        if positions:
            grant, allocation, first = _positions(cli, context(), lane, intent, status, strategy,
                                                   instrument, identity, owner, expires // 1000000)
            amount = "0"
        else:
            if amount is None:
                return dict(status="FUNDING_REQUIRED", funding_required=True, asset=svc["quote"],
                            available=balance["free"], summary=strategy)
            if cli.decimal_cash(amount) > cli.decimal_cash(balance["free"]):
                raise ValueError("Manual 可用资金不足 / Insufficient available funds in Manual")
            ctx = context()
            allocation = dict(action="allocate", allocation_id="book-" + identity, task_id=task or "task-" + identity,
                              strategy_id=strategy, amount=amount, allow_additional_principal=False)
            if task is None:
                data = dict(action="authorize", grant_id="grant-" + identity, max_principal=amount,
                            task_id=allocation["task_id"], task_limit=amount, strategy_ids=[strategy],
                            allow_rotation=False, allow_additional_principal=False, expires_at_ms=str(expires // 1000000))
                if instrument != svc["domain"]["instrument"]:
                    data["instrument"] = instrument
                first = funding._preview(ctx, data)
                plan = funding._review(ctx, first["review_id"])["plan"]["request"]
                grant = {k:v for k,v in plan.items() if k not in ("action", "command_id")}
                grant.update(principal="private-operator", credential_binding=owner, revoked=False)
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
        cli.capital_contract(payload, svc["mode"], desk_limits=dict(max_order=intent["max_order"]))
        terms = dict(action="DESK_INITIAL", grant_sha256=cli._desk_digest(grant), owner=owner,
                     allocation_id=allocation["allocation_id"], allocation=allocation, first=first)
        book = dict(contract=ref, strategy=strategy, funding=terms)
        lines = [f"{svc['domain']['account']} · {instrument} · {strategy}",
                 ("本次从 Manual 划拨 " if zh else "Transfer from Manual: ") + amount + " " + svc["quote"],
                 ("单笔上限 " if zh else "Order cap: ") + intent["max_order"] + " " + svc["quote"],
                 ("合同截止 " if zh else "Expires: ") + intent["expires_at"]]
        if positions:
            lines[1] = ("持仓划拨 · 新增现金 0" if zh else "Transfer positions · No additional cash")
            lines.extend(f"{r['source_strategy']} → {strategy} · {r['quantity']} {allocation['asset']}"
                         for r in allocation["sources"])
            if first["action"] == "renew":
                lines.append(("授权续期至合同截止时间，原资金限额不变。" if zh else
                              "Extend authorization to the contract expiry. Funding limits stay unchanged."))
        elif task is None:
            lines.append("仅授权此策略使用本次划拨金额，不自动追加。" if zh else
                         "Funding is limited to this strategy and this transfer. No automatic top-ups.")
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
    pending = dict(id=identity, review_sha256=args.confirm,
                   summary=("正在核对原划拨和激活记录" if zh else "Checking the original transfer and activation")
                   + " · " + strategy + " · " + terms["allocation"].get("amount", "0") + " " + svc["quote"])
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
    if first["action"] in ("authorize", "renew"):
        ctx = context()
        path = folder / (identity + ".transfer.json")
        allocation = terms["allocation"]
        if positions:
            allocation = dict(allocation, financial_revision=str(int(allocation["financial_revision"]) + 1))
        if not path.exists():
            grant = cli._confirmed_desk_grant(ctx["status"], owner)
            if cli._desk_digest(grant) != terms["grant_sha256"] or not positions and any(
                    b["strategy_id"] == strategy for b in ctx["status"]["capital"]["allocations"]):
                return _outcome("STALE")
            funding._record(path, funding._preview(ctx, allocation))
        transfer = cli.document(path)
        if funding._review(ctx, transfer["review_id"])["input"] != allocation:
            raise ValueError("Transfer differs from confirmation")
        reply = funding._confirm(ctx, transfer["review_id"], transfer["digest"])
        if reply["stage"] != "DURABLE":
            return _transfer_outcome(reply) if positions else _outcome(reply["stage"])

    child = copy(args)
    del child.initial_flow
    child.confirm = None
    child.begin_submission = lambda: None
    activation = folder / (identity + ".activation.json")
    if not activation.exists():
        try:
            preview = cli._desk_contract(child, lane, svc, intent, request, expires)
        except ValueError:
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
    except cli.BookSubmissionError:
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
