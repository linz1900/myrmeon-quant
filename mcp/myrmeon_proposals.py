"""Data-only inbox. No credential, lane, approval, or execution dependencies."""
from datetime import datetime, timezone
from decimal import Decimal, localcontext
from hashlib import sha256
import json
from pathlib import Path
import re

from myrmeon_mcp_ledger import atomic_write_text, file_lock


def reject_secret_fields(value):
    """Never persist credentials pasted as fields of an otherwise valid contract."""
    pending = [value]
    reserved = {"privatekey", "apikey", "apisecret", "secret", "secretkey", "passphrase",
                "credential", "credentials", "accesstoken", "signingkey", "password",
                "mnemonic", "seedphrase", "clobcredentials", "apipassphrase"}
    while pending:
        node = pending.pop()
        if isinstance(node, dict):
            if any(re.sub(r"[^a-z0-9]", "", key.casefold()) in reserved for key in node):
                raise ValueError("Use an existing account. Credentials do not belong in a contract")
            pending.extend(node.values())
        elif isinstance(node, list):
            pending.extend(node)


def _check_ticket_limits(intent):
    if intent.get("kind") != "SINGLE_EXECUTION":
        if "inherit_account_limits" in intent:
            raise ValueError("Inheritance requires a personal ticket")
        return
    if not isinstance(intent.get("execution", {}), dict) or not isinstance(intent.get("order", {}), dict):
        raise ValueError("Invalid ticket execution or order")
    inherited = "inherit_account_limits" in intent
    if inherited and (intent["inherit_account_limits"] is not True
                      or {"capital", "max_position_notional", "ticket_settings"} & intent.keys()):
        raise ValueError("Choose account inheritance or opening limits")
    options = intent.get("ticket_settings", {})
    if not isinstance(options, dict):
        raise ValueError("Invalid ticket settings")
    for key, low, high in (("max_open_orders", 1, 4096), ("price_band_bps", 0, 10000)):
        if key in options and (type(options[key]) is not int or not low <= options[key] <= high):
            raise ValueError(f"Invalid {key}")
    if "max_order" in intent:
        _amount(intent["max_order"])
    if ((intent.get("execution") or {}).get("venue") == "binance"
            and (intent.get("order") or {}).get("order_type") == "MARKET"
            and ("max_order" not in intent or intent["max_order"] == "999999999999999999.99999999")):
        raise ValueError("A Binance market order requires a finite ticket cap")


def normalize_contract(value):
    """Versioned data interface. Adapters retain their native financial units."""
    if not isinstance(value, dict):
        raise ValueError("Expected contract JSON")
    reject_secret_fields(value)
    if "restart_policy_v1" in value and (value["restart_policy_v1"] != "RESUME_IF_RUNNING"
            or "strategy" not in value or "single_execution" in value or value.get("kind", "CONTINUOUS") != "CONTINUOUS"):
        raise ValueError("Only a continuous strategy can request restart permission")
    if "position_transfer" in value and ("initial_allocation" in value or "single_execution" in value
            or not isinstance(value.get("execution", {}), dict) or value.get("execution", {}).get("product") == "PERP"):
        raise ValueError("Position transfers require a continuous cash strategy without initial_allocation")
    if "initial_allocation" in value:
        value = value.copy()
        amount = value.pop("initial_allocation")
        execution = value.get("execution", {})
        if (not isinstance(value.get("strategy"), dict) or "single_execution" in value
                or ("schema" not in value and value.get("kind") != "CONTINUOUS")
                or not isinstance(execution, dict) or execution.get("product") == "PERP"):
            raise ValueError("initial_allocation requires a continuous cash strategy")
        if (not isinstance(amount, str) or not re.fullmatch(
                r"(?:0|[1-9][0-9]{0,17})(?:[.][0-9]{1,8})?", amount)
                or not amount.strip("0.")):
            raise ValueError("initial_allocation requires a positive decimal string")
    if "schema" not in value:
        if ("reinvest_bps" in value or value.get("kind") == "CONTINUOUS" and {"capital", "opening_budget"} & value.keys()
                and value.get("execution", {}).get("product") != "PERP"):
            raise ValueError("Remove legacy capital or profit settings. Manage cash strategies in Funding.")
        _check_ticket_limits(value)
        return value, None
    if value["schema"] != "myrmeon-manual-contract/1":
        raise ValueError("Unsupported manual contract schema")
    if set(value) - {"schema", "strategy", "single_execution", "execution", "limits", "validity", "account", "wind_down", "additional_markets", "position_transfer", "restart_policy_v1"}:
        raise ValueError("Unknown manual contract field")
    if ("strategy" in value) == ("single_execution" in value):
        raise ValueError("Supply strategy or single_execution")
    for key in ("execution", "limits", "validity"):
        if not isinstance(value.get(key), dict):
            raise ValueError(f"Required object: {key}")
    execution, limits, validity = (value[k] for k in ("execution", "limits", "validity"))
    limits = dict(limits)
    inherited = "inherit_account_limits" in limits
    required = {"inherit_account_limits"} if inherited else {"max_order"}
    if inherited and "max_order" in limits:
        required.add("max_order")
    if "fee_upper_bps" in limits:
        required.add("fee_upper_bps")
    if "fee_upper_bps" in limits and (type(limits["fee_upper_bps"]) is not int or not 0 <= limits["fee_upper_bps"] <= 10000):
        raise ValueError("Expected a fee ceiling in integer basis points")
    if not inherited and ("single_execution" in value or execution.get("product") == "PERP"):
        required.add("capital")
    if not inherited and execution.get("venue") == "binance":
        required.add("max_position_notional")
    settings = limits.pop("ticket_settings", None)
    if "ticket_settings" in value["limits"] and ("single_execution" not in value or not isinstance(settings,dict)):
        raise ValueError("Ticket settings require a single execution and explicit limits")
    if execution.get("venue") == "binance" and execution.get("product") in ("SPOT", "PERP"):
        expected = {"venue", "product", "instrument", "base", "quote"}
        if execution["product"] == "PERP":
            expected |= {"initial_margin_bps", "maintenance_margin_bps"}
        elif "inventory" in execution:
            expected.add("inventory")
        if set(execution) != expected or set(limits) != required or set(validity) != {"expires_at"}:
            raise ValueError("Check Binance binding, limits and expiry. Tickets and USD-M require capital")
        intent = dict(execution=execution, **limits, **validity)
    elif execution.get("venue") != "polymarket" or execution.get("product") != "PREDICTION_CLAIM":
        raise ValueError("Manual adapter unavailable for this venue/product")
    elif set(execution) != {"venue", "product", "market", "asset_id", "outcome", "tick_size"}:
        raise ValueError("execution needs venue, product, market, asset_id, outcome and tick_size")
    elif set(limits) != required or set(validity) != {"expires_at"}:
        raise ValueError("Expected max_order and expires_at. Tickets require capital")
    else:
        intent = {k: execution[k] for k in ("market", "asset_id", "outcome", "tick_size")}
        intent.update(limits)
        intent.update(validity)
    if settings is not None:
        intent["ticket_settings"]=settings
    if "additional_markets" in value:
        routes=value["additional_markets"]
        if (not isinstance(routes,list) or not 1<=len(routes)<=(31 if execution["product"]=="PREDICTION_CLAIM" else 63)
                or any(not isinstance(row,dict) for row in routes)
                ):
            raise ValueError("Expected 1 to 63 supplemental Binance bindings or 1 to 31 supplemental outcomes")
        intent["additional_markets"]=routes
    if "wind_down" in value:
        if "strategy" not in value or not isinstance(value["wind_down"], dict):
            raise ValueError("Wind-down needs a continuous strategy and explicit limits")
        intent["wind_down"] = value["wind_down"]
    if "position_transfer" in value:
        transfer = value["position_transfer"]
        if ("strategy" not in value or not isinstance(transfer, dict)
                or set(transfer) != {"sources"} or not isinstance(transfer["sources"], list)
                or not 1 <= len(transfer["sources"]) <= 8):
            raise ValueError("position_transfer requires explicit continuous-strategy sources")
        sources = []
        for source in transfer["sources"]:
            if not isinstance(source, dict) or set(source) != {"source", "quantity"}:
                raise ValueError("position_transfer source requires source and quantity")
            name, quantity = source["source"], source["quantity"]
            if (not isinstance(name, str) or not re.fullmatch(r"[A-Za-z0-9._:-]{1,128}", name)
                    or not isinstance(quantity, str)
                    or not re.fullmatch(r"(?:0|[1-9][0-9]{0,17})(?:[.][0-9]{1,8})?", quantity)
                    or Decimal(quantity) <= 0):
                raise ValueError("position_transfer source or quantity is invalid")
            sources.append(dict(source=name, quantity=quantity))
        if len({row["source"] for row in sources}) != len(sources):
            raise ValueError("position_transfer sources must be unique")
        intent["position_transfer"] = dict(sources=sources)
    if "strategy" in value:
        intent.update(kind="CONTINUOUS", strategy=value["strategy"])
        if "restart_policy_v1" in value:
            intent["restart_policy_v1"] = value["restart_policy_v1"]
    else:
        single = value["single_execution"]
        if not isinstance(single, dict) or set(single) - {"wait_policy"} != {"id", "order"}:
            raise ValueError("single_execution needs id and order")
        if "wait_policy" in single:
            if single["wait_policy"] != "UNTIL_DEADLINE":
                raise ValueError("Unsupported waiting policy")
            intent["wait_policy"] = single["wait_policy"]
        intent.update(kind="SINGLE_EXECUTION", execution_id=single["id"], order=single["order"])
    _check_ticket_limits(intent)
    return intent, value.get("account")



def encode(principal, contract):
    if not isinstance(principal, str) or not principal.isprintable() or len(principal) > 128:
        raise ValueError("Invalid principal")
    if not isinstance(contract, dict):
        raise ValueError("Supply a versioned manual contract")
    if contract.get("schema") == "myrmeon-operation-proposal/1":
        operation = contract.get("operation")
        expected = {"id":32, "revision":64}
        if operation == "CANCEL":
            expected.update(order=64,order_revision=64)
        elif operation not in ("REDUCE_ONLY","CLOSE_AND_STOP","EMERGENCY_STOP"):
            raise ValueError("Unknown action")
        if (set(contract) != set(expected) | {"schema","operation"} or
                any(not re.fullmatch("[0-9a-f]{%d}" % length, contract[k]) for k,length in expected.items())):
            raise ValueError("Supply exact contract and revision references")
    elif contract.get("schema") == "myrmeon-manual-contract/1":
        intent, _ = normalize_contract(contract)
        if not isinstance(intent.get("order", intent.get("strategy")), dict):
            raise ValueError("Supply an order or a strategy")
    else:
        raise ValueError("Unsupported proposal version")
    raw = json.dumps({"principal":principal, "contract":contract}, sort_keys=True, allow_nan=False,
                     ensure_ascii=False, separators=(",", ":"))
    if len(raw.encode()) > 450_000:
        raise ValueError("Proposal too large")
    return raw, sha256(raw.encode()).hexdigest()


def _amount(raw):
    if not isinstance(raw, str) or not re.fullmatch(r"(?:0|[1-9][0-9]{0,17})(?:\.[0-9]{1,8})?", raw) or Decimal(raw) <= 0:
        raise ValueError("Use positive decimal strings with up to eight fractional digits")
    return Decimal(raw)


def _execution(market, limits, bridge, ticket):
    if "market_id" in market:
        from myrmeon_mcp_polymarket import resolved_book, market_claim_fields, market_fee_bps
        book, row = resolved_book(market, bridge)
        if row.get("id") != market["market_id"] or row.get("closed") is not False or row.get("acceptingOrders") is not True or row.get("active") is False:
            raise ValueError("Market is unavailable for orders")
        tick = Decimal(str(book["book"]["tick_size"]))
        if not tick.is_finite() or not 0 < tick < 1 or tick.normalize().as_tuple().exponent < -8:
            raise ValueError("Unsupported market price step")
        fee = market_fee_bps(row)
        if fee is None or fee > limits.get("fee_upper_bps", 10000):
            raise ValueError("Market fee unavailable or above the requested ceiling")
        if ticket:
            limits["fee_upper_bps"] = fee
        return dict(venue="polymarket", product="PREDICTION_CLAIM", market=market_claim_fields(row),
                    asset_id=book["claim"]["asset_id"], outcome=market["outcome"],
                    tick_size=format(tick.normalize(), "f")), book["claim"]["instrument"]
    base, quote = market["base"], market["quote"]
    if base == quote or any(not re.fullmatch("[A-Z0-9]{1,20}", v) for v in (base, quote)):
        raise ValueError("Use distinct uppercase Binance base and quote assets")
    if market["product"] == "PERP":
        if not 0 < market.get("maintenance_margin_bps", 0) <= market.get("initial_margin_bps", 0) <= 10000:
            raise ValueError("Supply USD-M initial and maintenance margin in basis points")
    elif set(market) != {"base","quote","product"}:
        raise ValueError("Margin settings require PERP")
    return dict(venue="binance", instrument=base+quote, **market), base+quote


def _ticket(args, execution, limits):
    key, order = args.get("execution_id", ""), args["order"]
    if not re.fullmatch(r"[A-Za-z0-9_.-]{1,96}", key):
        raise ValueError("Supply a stable execution_id for this ticket")
    fields = {"side","order_type","quantity"}
    kind = order["order_type"]
    if execution["venue"] == "polymarket":
        if kind not in ("GTC","FAK","FOK") or not 0 < _amount(order.get("price")) < 1 or Decimal(order["price"]) % Decimal(execution["tick_size"]):
            raise ValueError("Use GTC, FAK or FOK with a tick-aligned price between zero and one")
        fields.add("price")
        if order["side"] == "BUY" and kind != "GTC":
            fields.remove("quantity")
            fields.add("total_pusd")
    else:
        if kind == "LIMIT":
            fields.update(("price","time_in_force"))
        elif kind != "MARKET":
            raise ValueError("Use LIMIT or MARKET for Binance")
        if execution["product"] == "PERP" and "reduce_only" in order:
            fields.add("reduce_only")
    if fields != set(order):
        raise ValueError("Expected order fields: " + ", ".join(sorted(fields)))
    cap = _amount(limits["max_order"]) if "max_order" in limits else None
    if "total_pusd" in order:
        total = _amount(order["total_pusd"])
        if (cap is not None and total > cap) or total % Decimal("0.000001"):
            raise ValueError("Budget exceeds max_order or is not in whole micro-pUSD")
    else:
        qty = _amount(order["quantity"])
        with localcontext() as context:
            context.prec = 60
            notional = qty * _amount(order["price"]) if "price" in order else None
            if notional is not None and cap is not None and notional > cap:
                raise ValueError("Order value exceeds max_order")
    return dict(id=key, order=order)


def generate_contract(args, bridge):
    reject_secret_fields(args)
    ticket = "order" in args
    if ticket == ("strategy" in args) or (ticket and ("wind_down" in args or "initial_allocation" in args or "position_transfer" in args)) or (not ticket and "execution_id" in args):
        raise ValueError("Choose one order with execution_id or one continuous strategy")
    expires = datetime.fromisoformat(args["expires_at"].replace("Z","+00:00"))
    if expires.tzinfo is None or expires <= datetime.now(timezone.utc):
        raise ValueError("Use a future expiry with a timezone")
    limits = dict(args["limits"])
    for name in ("capital", "max_order", "max_position_notional"):
        if name in limits:
            _amount(limits[name])
    execution, instrument = _execution(args["market"], limits, bridge, ticket)
    draft = dict(schema="myrmeon-manual-contract/1", account=args["account"], execution=execution,
                 limits=limits, validity=dict(expires_at=args["expires_at"]))
    if ticket:
        draft["single_execution"] = _ticket(args, execution, limits)
    else:
        strategy = args["strategy"]
        scope = dict(venue=execution["venue"], product=execution["product"], instrument=instrument)
        if strategy.get("execution_scope") != scope:
            raise ValueError("Strategy execution_scope must match the selected market")
        manifest = strategy["manifest"]
        if "LIVE" not in manifest["mode_compat"] or not manifest.get("order_deadline_ns") or manifest["strategy_id"] == "desk-tickets":
            raise ValueError("Compose a live-compatible strategy with order_deadline_ns and its own strategy_id")
        if bridge.validate_manifest(strategy).get("ok") is not True:
            raise ValueError("Native strategy validation failed")
        draft.update({k:args[k] for k in ("strategy","initial_allocation","position_transfer","wind_down") if k in args})
    encode("generator", draft)
    return draft


def folder(root):
    root = Path(root).resolve(strict=True)
    inbox = root / "contract-inbox"
    if inbox.resolve() != inbox or (inbox / ".lock").resolve() != inbox / ".lock":
        raise ValueError("Invalid inbox location")
    return inbox


def _object_at(path, limit):
    if path.resolve(strict=True) != path or not path.is_file() or path.stat().st_size > limit:
        raise ValueError("Invalid proposal record")

    def unique(pairs):
        value = dict(pairs)
        if len(value) != len(pairs):
            raise ValueError("Duplicate proposal field")
        return value

    result = json.loads(path.read_bytes(), object_pairs_hook=unique)
    if not isinstance(result, dict):
        raise ValueError("Invalid proposal record")
    return result


def _original(root, proposal_id, *, archived=False):
    if not isinstance(proposal_id, str) or not re.fullmatch("[0-9a-f]{64}", proposal_id):
        raise ValueError("Invalid proposal identity")
    path = folder(root) / (proposal_id + ".json")
    if archived:
        prior = path.with_suffix(".archived")
        if prior.exists():
            if path.exists():
                raise ValueError("Ambiguous proposal origin")
            path = prior
    document = _object_at(path, 450_000)
    draft = document.get("contract")
    if (set(document) != {"principal", "contract"} or not isinstance(draft, dict)
            or draft.get("schema") != "myrmeon-manual-contract/1"
            or encode(document["principal"], draft)[1] != proposal_id):
        raise ValueError("Proposal origin changed")
    return document


def _receipt_pin(proposal_id, identity, review, intent):
    # Bind the original account, immutable book or ticket, lane and native review.
    # This commitment has no approval or submission authority.
    payload = dict(schema="myrmeon-proposal-receipt/1", proposal_id=proposal_id,
                   receipt_id=identity, review=review, intent=intent)
    raw = json.dumps(payload, sort_keys=True, ensure_ascii=False, allow_nan=False, separators=(",", ":"))
    return dict(proposal_id=proposal_id, binding_sha256=sha256(raw.encode()).hexdigest())


def reviewed_origin(root, proposal_id, draft, identity, review, intent):
    # Missing, edited and account-free drafts keep ordinary submission semantics.
    # No inbox lock is held during preview, confirmation or status reads.
    try:
        envelope = _original(root, proposal_id)
        if (not review.get("account") or draft.get("account") != review["account"]
                or review.get("market_only") or review.get("strategy") == "personal-account"
                or encode(envelope["principal"], draft)[1] != proposal_id):
            return None
        return _receipt_pin(proposal_id, identity, review, intent)
    except (OSError, ValueError, KeyError, TypeError, RuntimeError, OverflowError):
        return None


def resolve_receipt(data_root: Path, config_root: Path, principal: str, account: str,
                    proposal_id: str) -> str | None:
    # Never infer a submission from order or strategy labels.
    try:
        envelope = _original(data_root, proposal_id, archived=True)
    except FileNotFoundError:
        return None
    if (envelope["principal"] != principal or not isinstance(account, str)
            or not re.fullmatch("[a-z0-9_-]{1,64}", account)
            or envelope["contract"].get("account") != account):
        return None
    expected, _ = normalize_contract(envelope["contract"])
    directory = Path(config_root).resolve(strict=True) / "personal" / "manual-contracts"
    if directory.resolve() != directory:
        raise ValueError("Invalid proposal receipt folder")
    found = None
    for path in directory.glob("*.submitted.json"):
        identity = path.name.removesuffix(".submitted.json")
        if not re.fullmatch("[a-f0-9]{32}", identity):
            continue
        try:
            attempt = _object_at(path, 8192)
        except (OSError, ValueError, RuntimeError):
            # An unidentified receipt is never evidence of another proposal.
            continue
        link = attempt.get("proposal_link")
        if not isinstance(link, dict) or link.get("proposal_id") != proposal_id:
            continue
        try:
            review = _object_at(directory / (identity + ".review.json"), 4_000_000)
            intent = _object_at(directory / (identity + ".json"), 2_000_000)
        except FileNotFoundError:
            return None
        if (review.pop("proposal_link", None) != link
                or attempt.get("state") != "SUBMISSION_PENDING"
                or not isinstance(review.get("review"), str)
                or not re.fullmatch("[0-9a-f]{64}", review["review"])
                or attempt.get("review_sha256") != review["review"]
                or review.get("account") != account or review.get("replacement")
                or review.get("market_only") or review.get("strategy") == "personal-account"
                or not isinstance(review.get("lane"), str)
                or not re.fullmatch(f"live/owner-{account}/[0-9a-f]{{24}}", review["lane"])
                or _receipt_pin(proposal_id, identity, review, expected) != link
                or _receipt_pin(proposal_id, identity, review, intent) != link):
            raise ValueError("Proposal submission binding changed")
        if found is not None:
            return None
        found = identity
    return found


def push(root, principal, contract):
    raw, key = encode(principal, contract)
    inbox = folder(root)
    inbox.mkdir(exist_ok=True)
    with file_lock(inbox / ".lock", wait=False) as acquired:
        if not acquired:
            raise ValueError("Inbox busy")
        target = inbox / (key + ".json")
        if target.exists():
            if target.resolve() != target or target.stat().st_size != len(raw.encode()) or target.read_bytes() != raw.encode():
                raise ValueError("Conflicting draft")
        elif not (inbox / (key + ".archived")).exists():
            if sum(1 for _ in inbox.glob("*.json")) >= 64:
                raise ValueError("Inbox full")
            atomic_write_text(target, raw)
    return {"proposal_id": key, "status": "DELIVERED", "execution_authorized": False}


def desktop(root, operation, proposal_id=None):
    inbox = folder(root)
    if operation == "list" and proposal_id is None:
        if not inbox.exists():
            return []
        # Do not parse or render untrusted contract content during enumeration.
        rows = [{"id": p.stem, "received": p.stat().st_mtime} for p in inbox.glob("*.json")
                if re.fullmatch("[a-f0-9]{64}", p.stem) and p.resolve() == p and p.is_file()]
        return sorted(rows, key=lambda r:r["received"], reverse=True)[:64]
    if operation not in ("read", "archive") or not re.fullmatch("[a-f0-9]{64}", proposal_id or ""):
        raise ValueError("Invalid inbox request")
    path = inbox / (proposal_id + ".json")
    with file_lock(inbox / ".lock", wait=False) as acquired:
        if not acquired or path.resolve() != path or not path.is_file():
            raise ValueError("Draft unavailable")
        if operation == "archive":
            path.rename(path.with_suffix(".archived"))
            return {"archived":True}
        if path.stat().st_size > 450_000:
            raise ValueError("Draft too large")
        data = json.loads(path.read_bytes())
        raw, key = encode(data["principal"], data["contract"])
        if proposal_id != key:
            raise ValueError("Draft identity changed")
        return json.loads(raw)
