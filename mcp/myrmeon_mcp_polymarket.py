"""Public prediction-market discovery. Trading permissions are handled by the Rust service."""
import hashlib
import json
import re
import time
from decimal import Decimal, ROUND_CEILING
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

from myrmeon_mcp_rustbridge import BridgeError

GAMMA = "https://gamma-api.polymarket.com"
CLOB = "https://clob.polymarket.com"
DATA = "https://data-api.polymarket.com"
CONDITION = re.compile(r"0x[0-9a-fA-F]{64}\Z")
SEARCH_CURSOR = re.compile(r"search:([1-9][0-9]{0,8}):([0-9]{1,9})\Z")


def read_public(host, path, params):
    url = host + path + ("?" + urlencode(params) if params else "")
    request = Request(url, headers={"Accept": "application/json", "User-Agent": "Myrmeon-public-discovery/1"})
    attempts = []
    for attempt in range(3):
        started = time.time_ns()
        try:
            with urlopen(request, timeout=15) as response:
                body = response.read()
                seen = time.time_ns()
                attempts.append({"started_at_ns": started, "received_at_ns": seen, "http_status": response.status})
            return json.loads(body, parse_float=Decimal), {
                "url": url, "received_at_ns": seen, "body_sha256": hashlib.sha256(body).hexdigest(), "attempts": attempts
            }
        except HTTPError as error:
            if error.code not in (502, 503, 504):
                raise BridgeError("POLYMARKET_PUBLIC_DATA_UNAVAILABLE", f"{url}: HTTP {error.code}") from error
            detail = f"HTTP {error.code}"
        except (URLError, OSError) as error:
            detail = str(error)
        except ValueError as error:
            raise BridgeError("POLYMARKET_PUBLIC_DATA_INVALID", f"{url}: {error}") from error
        attempts.append({"started_at_ns": started, "error": detail})
        if attempt < 2:
            time.sleep(0.25 * (attempt + 1))
    raise BridgeError("POLYMARKET_PUBLIC_DATA_UNAVAILABLE", f"{url}: {attempts}")


def market_fee_bps(row):
    if row.get("feesEnabled") is False:
        return 0
    schedule = row.get("feeSchedule") or {}
    if row.get("feesEnabled") is True and type(schedule.get("exponent")) is int and schedule["exponent"] >= 1 and "rate" in schedule:
        rate = Decimal(str(schedule["rate"]))
        if rate.is_finite() and 0 < rate <= 1:
            return int((rate * 10000).to_integral_value(rounding=ROUND_CEILING))
    return None


def market_claim_fields(row):
    # Select fields without changing their wire types. Exactly one Rust adapter parses
    # version and IDs for catalog, Reader, strategies and execution.
    fields = ("id", "version", "conditionId", "question", "slug", "outcomes", "active",
              "closed", "acceptingOrders", "negRisk", "resolutionSource", "resolutionStatus",
              "umaResolutionStatus", "endDate", "feesEnabled", "positionIds", "clobTokenIds")
    return {key: row[key] for key in fields if key in row}


def describe(rows, bridge):
    reader = bridge.control_bin.with_name("myrmeon-reader" + bridge.control_bin.suffix)
    selected = [market_claim_fields(row) for row in rows]
    return bridge.run_json(reader, ["--polymarket-claims"], json.dumps(selected), label="polymarket-claims")["json"]


def search_markets(args, bridge):
    query = args["query"].strip()
    if not query:
        raise BridgeError("INVALID_MARKET_QUERY", "Enter a nonblank market or event keyword")
    page, offset = 1, 0
    if "cursor" in args:
        match = SEARCH_CURSOR.fullmatch(args["cursor"])
        if not match:
            raise BridgeError("INVALID_MARKET_CURSOR", "Use a cursor returned for this market search")
        page, offset = map(int, match.groups())
    limit = args.get("limit", 20)
    document, origin = read_public(GAMMA, "/public-search", {"q": query, "page": page,
        "limit_per_type": min(limit, 20), "search_tags": "false", "search_profiles": "false"})
    events = document.get("events") if isinstance(document, dict) else None
    pagination = document.get("pagination") if isinstance(document, dict) else None
    if (events is not None and not isinstance(events, list)) or not isinstance(pagination, dict) or type(pagination.get("hasMore")) is not bool:
        raise BridgeError("POLYMARKET_PUBLIC_DATA_INVALID", "Invalid Gamma search response")

    rows, seen = [], set()
    for event in events or []:
        markets = event.get("markets") if isinstance(event, dict) else None
        if markets is not None and not isinstance(markets, list):
            raise BridgeError("POLYMARKET_PUBLIC_DATA_INVALID", "Invalid Gamma event markets")
        for market in markets or []:
            if not isinstance(market, dict) or not isinstance(market.get("id"), str):
                raise BridgeError("POLYMARKET_PUBLIC_DATA_INVALID", "Invalid Gamma market identity")
            if market["id"] in seen or ("closed" in args and market.get("closed") is not args["closed"]):
                continue
            seen.add(market["id"])
            rows.append(market)

    end = offset + limit
    next_cursor = None
    if end < len(rows):
        next_cursor = f"search:{page}:{end}"
    elif pagination["hasMore"]:
        next_cursor = f"search:{page + 1}:0"
    selected = rows[offset:end]
    return {"markets": describe(selected, bridge) if selected else [], "next_cursor": next_cursor, "source": origin}


def call(name, args, bridge):
    if name == "discover_polymarket_markets":
        if "query" in args:
            return search_markets(args, bridge)
        params = {"limit": args.get("limit", 20)}
        if "closed" in args:
            params["closed"] = str(args["closed"]).lower()
        if "cursor" in args:
            if SEARCH_CURSOR.fullmatch(args["cursor"]):
                raise BridgeError("INVALID_MARKET_CURSOR", "Repeat the query to continue a market search")
            params["after_cursor"] = args["cursor"]
        doc, origin = read_public(GAMMA, "/markets/keyset", params)
        return {"markets": describe(doc["markets"], bridge), "next_cursor": doc.get("next_cursor"),
                "source": origin}
    if name == "read_polymarket_trades":
        condition = args["condition_id"]
        if not CONDITION.fullmatch(condition):
            raise BridgeError("INVALID_CONDITION", "Expected a hexadecimal 32-byte condition ID")
        params = {"condition": condition, "limit": args.get("limit", 20)}
        if "cursor" in args:
            params["cursor"] = args["cursor"]
        doc, origin = read_public(DATA, "/v2/trades", params)
        if not isinstance(doc.get("data"), list) or not isinstance(doc.get("pagination"), dict):
            raise BridgeError("POLYMARKET_HISTORY_SCHEMA", "Missing Data API v2 page")
        # Preserve decimal values exactly across the MCP JSON bridge.
        trades = json.loads(json.dumps(doc["data"], default=str))
        return {"trades": trades, "next_cursor": doc["pagination"]["next_cursor"], "source": origin,
                "time_basis": "Historical venue facts observed at this public read; no original local receive timestamp"}
    return resolved_book(args, bridge)[0]


def resolved_book(args, bridge):
    mid = args["market_id"]
    if not mid.isascii() or not mid.isdigit():
        raise BridgeError("INVALID_MARKET", "Expected a Gamma numeric market ID")
    row, origin = read_public(GAMMA, "/markets/" + mid, {})
    market, = describe([row], bridge)
    if market.get("id") != mid or market["mapping"] != "RESOLVED":
        raise BridgeError("POLYMARKET_MAPPING_UNAVAILABLE", str(market.get("reason", mid)))
    choices = [v for v in market["outcomes"] if v["name"] == args["outcome"]]
    if len(choices) != 1:
        raise BridgeError("POLYMARKET_OUTCOME_UNKNOWN", args["outcome"])
    claim = choices[0]
    book, book_origin = read_public(CLOB, "/book", {"token_id": claim["asset_id"]})
    if (book.get("asset_id") != claim["asset_id"] or book.get("market") != market["conditionId"]
            or ("version" in book and book["version"] != market["version"])):
        raise BridgeError("POLYMARKET_BOOK_IDENTITY", claim["instrument"])
    return {"market": market, "claim": claim, "book": json.loads(json.dumps(book, default=str)),
            "market_source": origin, "book_source": book_origin}, row
