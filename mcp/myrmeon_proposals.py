"""Data-only inbox. No credential, lane, approval, or execution dependencies."""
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


def normalize_contract(value):
    """Versioned data interface. Adapters retain their native financial units."""
    if not isinstance(value, dict):
        raise ValueError("Expected contract JSON")
    reject_secret_fields(value)
    if "schema" not in value:
        return value, None  # Existing connection intent remains readable.
    if value["schema"] != "myrmeon-manual-contract/1":
        raise ValueError("Unsupported manual contract schema")
    if set(value) - {"schema", "strategy", "single_execution", "execution", "limits", "validity", "account", "wind_down", "additional_markets"}:
        raise ValueError("Unknown manual contract field")
    if ("strategy" in value) == ("single_execution" in value):
        raise ValueError("Supply strategy or single_execution")
    for key in ("execution", "limits", "validity"):
        if not isinstance(value.get(key), dict):
            raise ValueError(f"Required object: {key}")
    execution, limits, validity = (value[k] for k in ("execution", "limits", "validity"))
    limits = dict(limits)
    settings = limits.pop("ticket_settings", None)
    if "ticket_settings" in value["limits"] and ("single_execution" not in value or not isinstance(settings,dict)):
        raise ValueError("Ticket settings require a single execution and explicit limits")
    if execution.get("venue") == "binance" and execution.get("product") in ("SPOT", "PERP"):
        expected = {"venue", "product", "instrument", "base", "quote"}
        if execution["product"] == "PERP":
            expected |= {"initial_margin_bps", "maintenance_margin_bps"}
        elif "inventory" in execution:
            expected.add("inventory")
        if set(execution) != expected or set(limits) != {"capital", "max_order", "max_position_notional", "fee_upper_bps"} or set(validity) != {"expires_at"}:
            raise ValueError("Expected Binance execution binding, capital, order and position caps, fee ceiling and expiry")
        intent = dict(execution=execution, **limits, **validity)
    elif execution.get("venue") != "polymarket" or execution.get("product") != "PREDICTION_CLAIM":
        raise ValueError("Manual adapter unavailable for this venue/product")
    elif set(execution) != {"venue", "product", "market", "asset_id", "outcome", "tick_size"}:
        raise ValueError("execution needs venue, product, market, asset_id, outcome and tick_size")
    elif set(limits) != {"capital", "max_order", "fee_upper_bps"} or set(validity) != {"expires_at"}:
        raise ValueError("Required limits: capital, max_order, fee_upper_bps; validity: expires_at")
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
    if "strategy" in value:
        intent.update(kind="CONTINUOUS", strategy=value["strategy"])
    else:
        single = value["single_execution"]
        if not isinstance(single, dict) or set(single) - {"wait_policy"} != {"id", "order"}:
            raise ValueError("single_execution needs id and order")
        if "wait_policy" in single:
            if single["wait_policy"] != "UNTIL_DEADLINE":
                raise ValueError("Unsupported waiting policy")
            intent["wait_policy"] = single["wait_policy"]
        intent.update(kind="SINGLE_EXECUTION", execution_id=single["id"], order=single["order"])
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


def folder(root):
    root = Path(root).resolve(strict=True)
    inbox = root / "contract-inbox"
    if inbox.resolve() != inbox or (inbox / ".lock").resolve() != inbox / ".lock":
        raise ValueError("Invalid inbox location")
    return inbox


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
