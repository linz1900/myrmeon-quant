"""Independent read-only responses for the synthetic Polygon permission peer."""
from eth_abi import encode
from eth_utils import keccak
from check_polymarket_signatures import ROUTES


# Existing local route vectors in check_polymarket_positions.py and
# myrmeon-runtime/src/polymarket.rs. These are not live policy discovery.
CTF = "0x4d97dcd97ec945f40cf65f87097ace5ea0476045"
V2 = "0x006f54f7f9a22e0000cc2ab60031000000ae9fef"
ADAPTER = "0xada2005600dec949baf300f4c6120000bdb6eaab"
PUSD = "0xc011a7e12a19f7b1f670d46f03b03f3342e82dfb"
MAXIMUM = 2**256 - 1


def permission_reply(witness, request):
    if request.get("method") != "eth_call":
        return None
    call, block = request["params"]
    data = bytes.fromhex(call["data"][2:])
    spender = keccak(text="allowance(address,address)")[:4]
    operator = keccak(text="isApprovedForAll(address,address)")[:4]
    if data[:4] not in (spender, operator):
        return None
    assert request["jsonrpc"] == "2.0" and block == "latest" and set(call) == {"data", "to"}
    cfg = witness.cfg
    version, neg = cfg["version"], cfg["negative_risk"]
    exchange = next(route[4] for route in ROUTES
                    if route[0] == version and (version == "v2" or route[1] == neg))
    uses_adapter = version == "v1" and neg is True
    if data[:4] == spender:
        assert uses_adapter and call["to"].lower() == PUSD
        targets = [ADAPTER]
    else:
        assert call["to"].lower() == (CTF if version == "v1" else V2)
        targets = [exchange] + ([ADAPTER] if uses_adapter else [])
    target, = [address for address in targets
               if data[4:] == encode(["address", "address"], [witness.funder, address])]
    deny = cfg.get("permission_denied")
    refused = deny == ("adapter" if target == ADAPTER else "operator")
    value = 0 if refused else (MAXIMUM if data[:4] == spender else 1)
    return "0x" + encode(["uint256"], [value]).hex()
