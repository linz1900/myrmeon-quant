"""Bind original, independently captured history for the synthetic peer only."""
import hashlib
import ipaddress
import json
from pathlib import Path


def _json(value):
    return json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode()


def bind_inventory(service, path, *, uid, first_ms, upper_exclusive=1, symbols=None,
                   orders=(), page_size=2):
    """Pin a known original bound. Never derive it from the largest visible ID."""
    venue = service["venue"]
    host, _, port = venue["addr"].rpartition(":")
    if (service["mode"] != "LIVE_CONTROLLED" or venue["adapter"] != "BINANCE_NATIVE_LOOPBACK"
            or not ipaddress.ip_address(host.strip("[]")).is_loopback or not 0 < int(port) <= 65535):
        raise ValueError("only a local synthetic profile can use this development helper")
    domain = service["domain"]
    if symbols is None:
        symbols = [domain["instrument"], *[item["instrument"] for item in domain.get("spot_instruments", [])]]
    keys = ("account_schema", "logical_run", "timeline", "domain", "base", "quote",
            "balances", "allocations", "inventory", "client_namespace")
    opening = hashlib.sha256(_json([service.get(key) for key in keys])).hexdigest()
    inventory = dict(schema="myrmeon-native-client-inventory/1",
        account=domain["account"], venue=domain["venue"], product=domain.get("product", "SPOT"),
        namespace=service["client_namespace"], logical_run=service["logical_run"],
        risk_domain=domain["risk_domain"], opening_digest=opening, uid=str(uid),
        first_ms=first_ms, upper_exclusive=upper_exclusive, exclusive=True, complete=True,
        symbols=sorted(symbols), orders=list(orders), page_size=page_size)
    raw = _json(inventory) + b"\n"
    path = Path(path).resolve()
    with path.open("xb") as f:
        f.write(raw)
    service.setdefault("recovery", {}).update(native_client_inventory=str(path),
        native_client_inventory_sha256=hashlib.sha256(raw).hexdigest())
    return inventory
