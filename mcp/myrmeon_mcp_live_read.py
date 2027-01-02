"""Bounded local Live observations. No launch, recovery, refresh or order operation."""
from __future__ import annotations

from hashlib import sha256
import json
from pathlib import Path
import re
import sys
import time
from types import SimpleNamespace
from uuid import uuid4

from myrmeon_mcp_schema import validate


def _string(pattern, size):
    return dict(type="string", minLength=1, maxLength=size, pattern=pattern)


def _inputs(**optional):
    return dict(type="object", required=["account"], additionalProperties=False,
                properties=dict(account=_string("[a-z0-9_-]{1,64}", 64), **optional))


_PAGE = _inputs(limit=dict(type="integer", minimum=1, maximum=25),
                cursor=_string(r"[a-f0-9]{32}\.[a-z0-9:-]{1,100}", 133))
_RECEIPT = _inputs(receipt_id=_string("[a-f0-9]{32}", 32), proposal_id=_string("[a-f0-9]{64}", 64))
TOOLS = [
    dict(name="get_live_account", inputSchema=_inputs(include_positions=dict(type="boolean")),
         description="Read one registered account's local service status, verified cash and reserves. "
                     "Check reserves_complete before treating recorded_reserves as exhaustive. "
                     "Optional include_positions returns a separate historical snapshot only. "
                     "Missing or expired evidence never means zero. No venue refresh."),
    dict(name="get_live_activity", inputSchema=_PAGE,
         description="Read one account's local requests, orders, fills and holds. Follow next_cursor "
                     "on the same account. Unknown outcomes do not prove non-delivery."),
    dict(name="get_live_contract", inputSchema=_RECEIPT,
         description="Read status and orders using exactly one desktop receipt_id or verified proposal_id "
                     "on one account. Strategy status covers active and selected orders only. "
                     "Delivery of a proposal does not prove submission or execution."),
    dict(name="get_live_pending_review", inputSchema=_PAGE,
         description="Read unresolved order outcomes from one local account, including rows dismissed "
                     "on the desktop. Follow next_cursor even on an empty page. No review changes."),
]
_SCHEMAS = {tool["name"]: tool["inputSchema"] for tool in TOOLS}


class _Unavailable(ValueError):
    """Codes only. Never return native diagnostics, paths or credential records."""


def _require(ok, code="LIVE_EVIDENCE_UNVERIFIED"):
    if not ok:
        raise _Unavailable(code)


def _fields(row, names):
    # Explicitly project scalar fields at every depth. No free-form diagnostic,
    # command, control target, capability, grant, market payload or secret.
    result = {}
    for name in names.split():
        if name not in row:
            continue
        value = row[name]
        if value is None or type(value) is bool:
            result[name] = value
        elif type(value) is int:
            result[name] = str(value) if name.endswith("_ns") or abs(value) >= 2**53 else value
        elif isinstance(value, str) and len(value) <= 256 and value.isprintable():
            result[name] = value
    return result


def _local(server, account):
    program = server.ROOT
    config = Path(server.setting("MYRMEON_DESKTOP_CONFIG_ROOT").strip() or server.GRANT_FILE.parent)
    _require(config.is_absolute() and config.resolve(strict=True) == config
             and (config / "personal").is_dir(), "LIVE_ACCOUNT_UNAVAILABLE")
    directory = program / "desktop" / "bridge"
    if str(directory) not in sys.path:
        sys.path.insert(0, str(directory))
    import operator_live as desktop
    _require(Path(desktop.__file__).resolve(strict=True) == directory / "operator_live.py")
    operator = desktop.PersonalOperator(config, program)
    # The existing desktop check creates the personal folder on first use.
    # Require an existing workspace before entering any receipt/status check.
    _require(operator.root == desktop.account_workspace(config, program))
    cli = operator.cli()
    catalog = cli.native("myrmeon-control", "credentials", "status", timeout=10)
    matches = [r for r in catalog.get("accounts", []) if r.get("account_id") == account]
    _require(catalog.get("ok") is True and len(matches) == 1, "LIVE_ACCOUNT_UNAVAILABLE")
    entry = matches[0]
    mode = entry.get("environment")
    if mode == "LIVE_CONTROLLED":
        # Use exactly the desktop's selected private loopback workspace.
        # Avoid importing workbench_bridge, which redirects process stdio.
        operator.bridge = SimpleNamespace(ROOT=program, _env=lambda name, default=None: server.setting(name) or default)
        lane, service, _ = operator._controlled_owner(cli, entry)
        binding = None
    else:
        _require(mode == "LIVE", "LIVE_ACCOUNT_UNAVAILABLE")
        lane = cli.registered_lane(operator.root, entry)
        _require(lane is not None, "LIVE_ACCOUNT_UNAVAILABLE")
        service = operator._service(cli, lane, entry)
        binding = desktop._stop_binding(cli, lane, service)
    domain = service["domain"]
    _require(domain["account"] == account and service["mode"] == mode)
    cli.local_addr(service["bind"])
    return SimpleNamespace(account=account, mode=mode, config=config, operator=operator,
                           desktop=desktop, cli=cli, lane=lane, service=service, binding=binding,
                           entry=entry, identity=(lane, entry["revision"], cli._desk_digest(service)))


def _reserves(responsibilities):
    rows = responsibilities.get("reserved")
    limit = responsibilities.get("detail_limit")
    count = responsibilities.get("reserve_count")
    if type(limit) is not int or limit <= 0:
        limit = None
    if type(count) is not int or count < 0:
        count = None
    records = [_fields(row, "asset amount") for row in rows] if isinstance(rows, list) else None
    valid = (records is not None and limit is not None and len(records) <= limit
             and all(isinstance(r.get("asset"), str) and r["asset"]
                     and isinstance(r.get("amount"), str) and re.fullmatch(r"[0-9]+(?:\.[0-9]{1,8})?", r["amount"])
                     and r["amount"].strip("0.") for r in records)
             and len({r["asset"] for r in records}) == len(records))
    # Legacy snapshots do not attest the total. At the limit, a complete
    # list and a truncated one are indistinguishable without both new fields.
    if "reserves_complete" in responsibilities or "reserve_count" in responsibilities:
        complete = valid and responsibilities.get("reserves_complete") is True and count == len(records)
    else:
        complete = valid and len(records) < limit
    return dict(recorded_reserves=records, reserve_count=count, reserve_detail_limit=limit,
                reserves_complete=complete)


def _positions(ctx):
    """Use only the single-account local cache for the last identity-matched read."""
    entry, domain = ctx.entry, ctx.service["domain"]
    revision = entry["revision"]
    _require(ctx.mode == "LIVE" and entry.get("live_enabled") is True
             and type(revision) is int and revision > 0
             and all(entry.get(k) == domain[k] for k in ("venue", "product")))
    saved = ctx.cli.native("myrmeon-control", "credentials", "observations", ctx.account, timeout=10)
    _require(saved["schema"] == "myrmeon-account-observations/1")
    row = saved["account"]
    at = row["last_attempt_at_ns"]
    _require(type(at) is int and 0 < at <= time.time_ns() and row.get("last_matched_at_ns") == at
             and type(row.get("credential_revision")) is int and row["credential_revision"] == revision
             and row.get("identity_comparison") == "MATCH" and row["identity"]["status"] == "OBSERVED"
             and isinstance(row["identity"]["data"], str) and row["identity"]["data"])

    def segment(name):
        part = row["segments"][name]
        _require(part["status"] == part["value"]["status"] == "OBSERVED"
                 and part["observed_at_ns"] == part["attempted_at_ns"] == at
                 and "partial_value" not in part and "error" not in part)
        return part["value"]

    product = domain["product"]
    if domain["venue"] == "binance" and product in ("SPOT", "PERP"):
        spot = product == "SPOT"
        _require(segment("account_type")["data"] == ("SPOT" if spot else "USD_M"))
        items = segment("balances" if spot else "positions")["data"]
        keys = ("free locked" if spot else "positionAmt entryPrice markPrice unRealizedProfit").split()
    else:
        _require(domain["venue"] == "polymarket" and product == "PREDICTION_CLAIM")
        positions = segment("positions")
        _require(positions["coverage"] == "COMPLETE_OPEN_POSITIONS")
        items, keys = positions["data"], ["current_size"]
    _require(isinstance(items, list))
    rows, seen = [], set()
    for item in items:
        symbol = item[{"SPOT": "asset", "PERP": "symbol", "PREDICTION_CLAIM": "token_id"}[product]]
        side = item["positionSide"] if product == "PERP" else "HOLDING"
        pattern = "[0-9]{1,80}" if product == "PREDICTION_CLAIM" else "[A-Za-z0-9_.-]{1,64}"
        _require(isinstance(symbol, str) and re.fullmatch(pattern, symbol)
                 and side in (("LONG", "SHORT", "BOTH") if product == "PERP" else ("HOLDING",))
                 and (symbol, side) not in seen)
        seen.add((symbol, side))
        amounts = {key: str(item[key]) for key in keys}
        _require(all(re.fullmatch(r"-?[0-9]{1,30}(?:\.[0-9]{1,24})?", v) for v in amounts.values()))
        if product == "SPOT" and all(not v.strip("-0.") for v in amounts.values()):
            continue
        rows.append(dict(instrument=symbol, side=side, **amounts))
        _require(len(rows) <= 100)
    return dict(observed_at_ns=str(at), historical_only=True, complete=True, product=product, rows=rows)


def _account(ctx):
    if ctx.mode != "LIVE":
        # Controlled grants do not attest to a registered private cash cut.
        page = _activity(ctx, {"limit": 1}, False)
        return dict(service_status="responding", revision=page["revision"], observed_at_ns=page["observed_at_ns"],
                    cash=None, complete=False, reason="REGISTERED_CASH_UNAVAILABLE", **_reserves({}))
    summary = dict(account_id=ctx.account, ticket_defaults=dict(quote=ctx.service["quote"]))
    result = ctx.desktop.read_account_status(ctx.cli, ctx.lane, True, summary, stop_binding=ctx.binding)
    if result is None:
        return dict(service_status=summary.get("service_status", "unavailable"), cash=None, revision=None,
                    observed_at_ns=str(time.time_ns()), complete=False, reason="SERVICE_STATUS_UNAVAILABLE",
                    **_reserves({}))
    synced, status, responsibilities, _, _ = result
    controls = summary["service_control"]
    local = summary.get("local_read") or {}
    cash = local.get("cash")
    fresh = (synced and local.get("trusted") is True and cash is not None
             and (local.get("expires_at_ms") or 0) > time.time_ns() // 1_000_000)
    reserves = _reserves(responsibilities)
    reason = ("CASH_STALE_OR_UNVERIFIED" if not fresh else
              "RECOVERY_INCOMPLETE" if not controls["economic_restore_complete"] else
              "RESERVE_DETAILS_INCOMPLETE" if not reserves["reserves_complete"] else None)
    return dict(service_status=summary["service_status"], revision=status.get("economic_revision"),
                observed_at_ns=str(time.time_ns()), complete=reason is None, reason=reason, **reserves,
                control=_fields(controls, "stopped gateway_stopped restore_epoch economic_restore_complete "
                                "account_sync_ready journal_durable writer_instance_id"),
                **_fields(summary, "last_sync_at_ns"),
                cash=_fields(cash, "asset financial_revision available ledger_free desk_free shared_free "
                             "venue_free reserved external_hold external_fee_bound") if fresh else None,
                cash_expires_at_ms=local.get("expires_at_ms") if fresh else None)


_TERMS = ("venue product instrument side price quantity quantity_kind order_type time_in_force "
          "max_order reduce_only deadline_ns wait_policy fee_upper_bps")


def _request(row):
    out = _fields(row, "request_id order_id state phase liability write reason _activity_ns")
    _require(out.get("request_id") and out.get("state"))
    if isinstance(row.get("original_terms"), dict):
        out["original_terms"] = _fields(row["original_terms"], _TERMS)
    return out


def _order(row):
    out = _fields(row, "id revision client_order_id venue_order_id venue product instrument side state price "
                  "quantity filled fees reserved_cash reserved_qty reserved_fee released order_type time_in_force "
                  "liability writer_started handed_off cancel_state cancel_transport created_ns reduce_only "
                  "position_side budget_asset")
    _require(out.get("id") and out.get("state"))
    for field, keys in (("buy_budget", "total_pusd max_principal_pusd"), ("quote_budget", "total max_principal")):
        if isinstance(row.get(field), dict):
            out[field] = _fields(row[field], keys)
    if isinstance(row.get("fills"), list):
        out["fills"] = [_fields(f, "id native_trade_id qty price fee fee_asset trade_occurrence_ns "
                                "order_transaction_ns at_ns") for f in row["fills"]]
    return out


def _activity(ctx, args, pending):
    fields = dict(account_id=ctx.account, pending_only=pending, limit=args.get("limit", 10))
    cursor = args.get("cursor")
    if cursor:
        prior, fields["cursor"] = cursor.split(".", 1)
    page = ctx.cli.personal_control(ctx.lane, "ACCOUNT_ACTIVITY", "read-" + uuid4().hex, **fields)
    scope = page["scope"]
    domain = ctx.service["domain"]
    _require(page["status"] == "OK" and page.get("pending_only") is pending
             and scope.get("mode") == ctx.mode and scope.get("account") == ctx.account
             and all(scope.get(k) == domain[k] for k in ("venue", "product", "instrument", "risk_domain"))
             and scope.get("writer_instance_id") and page.get("revision") and page.get("observed_at_ns"))
    # A sequence alone can be reused by another account or a replacement writer.
    pin = sha256(json.dumps([scope, pending, page["revision"]], sort_keys=True).encode()).hexdigest()[:32]
    _require(page.get("reason") != "REVISION_CHANGED" and (not cursor or prior == pin), "LIVE_REVISION_CHANGED")
    requests = [_request(row) for row in page["requests"]]
    by_id = {r["request_id"]: r for r in requests}
    _require(len(by_id) == len(requests))
    orders = []
    unverified = set(page["unverified"])
    _require(unverified <= by_id.keys())
    for raw in page["orders"]:
        row = _order(raw)
        request = raw.get("_request_id")
        if request is not None:
            _require(request in by_id and by_id[request].get("order_id") == row["id"]
                     and not raw.get("_strategy_id") and not raw.get("_capital_owner"))
            row["request_id"] = request
            if request in unverified or by_id[request]["state"] == "UNKNOWN":
                row["state"] = "UNKNOWN"
        elif raw.get("_strategy_id"):
            row.update(_fields(raw, "_strategy_id"))
            owner = raw.get("_capital_owner")
            if owner and owner.get("strategy_id") == raw["_strategy_id"]:
                row["contract"] = _fields(owner, "contract_id generation")
        orders.append(row)
    ids = {o["id"] for o in orders}
    _require(len(ids) == len(orders))
    next_key = page.get("next_cursor")
    complete = (page.get("complete") is True and not next_key and not unverified
                and all(r["state"] != "UNKNOWN" for r in requests + orders))
    return dict(revision=page["revision"], observed_at_ns=str(page["observed_at_ns"]),
                complete=complete, reason=page.get("reason") or (None if complete else "OUTCOME_UNVERIFIED"),
                next_cursor=pin + "." + next_key if next_key else None, requests=requests,
                orders=orders, unverified=sorted(unverified), pending_only=pending)


def _contract(server, ctx, args):
    receipt = args.get("receipt_id")
    proposal = args.get("proposal_id")
    if proposal:
        from myrmeon_proposals import resolve_receipt
        receipt = resolve_receipt(server.DATA_ROOT, ctx.config, server.PRINCIPAL, ctx.account, proposal)
        _require(receipt and re.fullmatch("[a-f0-9]{32}", receipt), "LIVE_PROPOSAL_UNBOUND")
    folder = ctx.operator.root / "manual-contracts"
    _require(folder.resolve(strict=True) == folder, "LIVE_CONTRACT_UNAVAILABLE")
    read = ctx.desktop._read_record
    reviewed = read(folder / (receipt + ".review.json"))
    _require(reviewed.get("account") == ctx.account
             and reviewed.get("lane") == ctx.lane.relative_to(ctx.operator.root).as_posix()
             and not reviewed.get("replacement"), "LIVE_CONTRACT_UNAVAILABLE")
    intent = read(folder / (receipt + ".json"))
    recorded = ctx.desktop._receipt_row(folder, receipt, reviewed,
                                         read(folder / (receipt + ".submitted.json")), intent)
    continuous = recorded["kind"] == "CONTINUOUS"
    if continuous:
        binding = recorded.get("order_binding")
        _require(binding and binding["lane_id"] == ctx.lane.name, "LIVE_CONTRACT_UNVERIFIED")
    else:
        personal = reviewed.get("personal") or {}
        _require(personal.get("terms", {}).get("account_scope") == ctx.account
                 and personal["terms"]["request_id"] == intent["execution_id"], "LIVE_CONTRACT_UNVERIFIED")
    # The existing STATUS path independently verifies the original reviewed
    # intent and native reply before exposing any order. Never use a strategy
    # name, client ID or a current-position match in place of that check.
    status = ctx.operator.manage(dict(id=receipt, operation="STATUS"))
    _require(status.get("account") == ctx.account and status.get("id") == receipt
             and status.get("revision") and status.get("continuous") is continuous
             and status.get("strategy") == recorded["strategy"], "LIVE_CONTRACT_UNVERIFIED")
    detail = _fields(status, "strategy venue product instrument orders_state economic_state "
                     "unknown_count stopped reducing draining exit_phase truncated")
    if continuous:
        _require(status.get("contract") == binding["contract_id"]
                 and status.get("capital_stop_generation") == binding["generation"], "LIVE_CONTRACT_UNVERIFIED")
        detail.update(_fields(binding, "contract_id generation"))
    else:
        request = _request(status["personal"])
        _require(request["request_id"] == intent["execution_id"], "LIVE_CONTRACT_UNVERIFIED")
        detail["request"] = request
    orders = [_order(o) for o in status["orders"]] if isinstance(status.get("orders"), list) else None
    complete = (orders is not None and not status.get("truncated") and not status.get("unknown_count")
                and all(o["state"] != "UNKNOWN" for o in orders)
                and (status.get("restored") is True if continuous else request["state"] != "UNKNOWN"))
    if not continuous and orders:
        _require(len(orders) == 1 and request.get("order_id") == orders[0]["id"],
                 "LIVE_CONTRACT_UNVERIFIED")
        if request["state"] == "UNKNOWN":
            orders[0]["state"] = "UNKNOWN"
    if proposal:
        _require(receipt == resolve_receipt(server.DATA_ROOT, ctx.config, server.PRINCIPAL, ctx.account, proposal),
                 "LIVE_PROPOSAL_UNBOUND")
    reason = None if complete else "CONTRACT_STATUS_INCOMPLETE"
    if continuous:
        # operator::status selects active orders plus an optional pinned order.
        # Even an untruncated empty result says nothing about past fills.
        scope = status.get("order_scope")
        if scope not in ("ACTIVE_AND_SELECTED", "SELECTED_ORDER"):
            scope = None
        detail.update(order_scope=scope, status_complete=complete and scope is not None,
                      order_history_complete=False)
        if complete:
            reason = "ORDER_HISTORY_NOT_QUERIED" if scope else "ORDER_SCOPE_UNVERIFIED"
    return dict(receipt_id=receipt, proposal_id=proposal, kind=recorded["kind"],
                revision=status["revision"], observed_at_ns=str(status.get("observed_at_ns") or time.time_ns()),
                complete=reason is None, reason=reason,
                orders=orders, **detail)


def call(server, name, args):
    """The server authorizes live_read both before dispatch and before disclosure."""
    try:
        validate(_SCHEMAS[name], args)
        if name == "get_live_contract" and ("receipt_id" in args) == ("proposal_id" in args):
            raise ValueError
    except Exception:
        raise ValueError("LIVE_READ_INVALID_ARGUMENT") from None
    try:
        ctx = _local(server, args["account"])
        if name == "get_live_account":
            result = _account(ctx)
            if args.get("include_positions"):
                try:
                    result["position_snapshot"] = _positions(ctx)
                except Exception:
                    result["position_snapshot"] = dict(historical_only=True, complete=False)
        elif name == "get_live_contract":
            result = _contract(server, ctx, args)
        else:
            result = _activity(ctx, args, name == "get_live_pending_review")
        _require(ctx.identity == _local(server, ctx.account).identity, "LIVE_REVISION_CHANGED")
        if result.get("cash") and result["cash_expires_at_ms"] <= time.time_ns() // 1_000_000:
            result.update(complete=False, reason="CASH_STALE_OR_UNVERIFIED", cash=None, cash_expires_at_ms=None)
        return dict(account=ctx.account, environment=ctx.mode, **result)
    except _Unavailable as failure:
        raise ValueError(str(failure)) from None
    except Exception:
        raise ValueError("LIVE_READ_UNAVAILABLE") from None
