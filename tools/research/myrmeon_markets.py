"""Read a private operator-configured synthetic catalog using the installed Replay binary.

The roots and effective local scope are host inputs. Never take them from a
tool payload. Only a local operator may invoke run_local_market. Discovery
does not issue an account grant, order, service command or live request.
"""
from __future__ import annotations

from contextlib import contextmanager
from copy import deepcopy
import importlib.util
from types import ModuleType
import sys
from uuid import uuid4
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import time


class MarketError(ValueError):
    """Fixed diagnostics suitable for host bridges."""

    def __init__(self, code: str):
        super().__init__(code)
        self.code = code


_INVALID = "LOCAL_MARKETS_INVALID"
_STALE = "LOCAL_MARKETS_STALE"
_UNAVAILABLE = "LOCAL_MARKETS_UNAVAILABLE"
_LIMIT = 1 << 20
_PIN = re.compile(r"[0-9a-f]{64}")
_KEYS = {"schema", "scope", "catalog_sha256", "capabilities_sha256", "markets"}
_MARKET = {"id", "venue", "listing", "native", "base", "quote", "model", "status",
           "revision", "as_of_ns", "terms_sha256", "operations"}
_FLAGS = {"supported", "configured", "authorized", "ready"}


class InstrumentCatalog:
    """Compose normalized adapter output in memory. Replay validates the complete document."""

    def __init__(self):
        self._definitions = {}
        self._entries = []
        self._routes = set()
        self._ids = set()
        self._providers = {}

    def define(self, *, venue: str, listing: str, name: str, specification: dict) -> None:
        """Register one version history or dated contract independently of the feeds."""
        key = (venue, listing)
        if (key in self._definitions or not isinstance(specification, dict)
                or not all(isinstance(v, str) and v.strip() for v in (venue, listing, name))):
            raise MarketError(_INVALID)
        if set(specification) == {"listings"}:
            history = specification["listings"]
            if not isinstance(history, list) or not any(
                    isinstance(row, dict) and (row.get("venue"), row.get("listing")) == key for row in history):
                raise MarketError(_INVALID)
        elif set(specification) == {"terms", "calendar"}:
            terms = specification["terms"]
            if not isinstance(terms, dict) or (terms.get("venue"), terms.get("listing")) != key:
                raise MarketError(_INVALID)
        else:
            raise MarketError(_INVALID)
        self._definitions[key] = (name, deepcopy(specification))

    def add_feed(self, *, market_id: str, venue: str, listing: str, provider: str,
                 observation: dict, simulation: dict | None = None) -> None:
        """Add one source and optional preconfigured strategy. Never infer a simulation binding."""
        key = (venue, listing)
        if key not in self._definitions or not isinstance(observation, dict):
            raise MarketError(_INVALID)
        name, spec = self._definitions[key]
        cash = "listings" in spec
        field = "binding" if cash else "source"
        binding = observation.get(field)
        keys = {"schema", field, "rows", "as_of_ns"}
        if not cash:
            keys.add("program")
        if (not isinstance(binding, dict) or set(observation) != keys
                or observation["schema"] != ("local-depth-inspection/1" if cash else "local-session-inspection/1")
                or cash and (binding.get("venue"), binding.get("instrument")) != key):
            raise MarketError(_INVALID)
        source = binding.get("alias")
        route = (venue, listing, source)
        if (not all(isinstance(v, str) and v.strip() for v in (source, provider, market_id))
                or self._providers.get(source, provider) != provider
                or route in self._routes or market_id in self._ids or len(self._ids) >= 64):
            raise MarketError(_INVALID)
        doc = dict(id=market_id, name=name, provider=provider, reference={**spec, **observation})
        if simulation is not None:
            if (not isinstance(simulation, dict) or not isinstance(simulation.get(field), dict)
                    or simulation[field].get("alias") != source):
                raise MarketError(_INVALID)
            doc["simulation"] = simulation
        self._entries.append(deepcopy(doc))
        self._providers[source] = provider
        self._ids.add(market_id)
        self._routes.add(route)

    def document(self) -> dict:
        """Return a detached catalog for staging. This grants no execution permission."""
        if not self._entries:
            raise MarketError(_INVALID)
        return {"schema": "local-market-catalog/2", "markets": deepcopy(self._entries)}


def _regular(path: Path, code: str):
    for part in (path.parent, path):
        info = part.lstat()
        if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise MarketError(code)
    if not stat.S_ISREG(info.st_mode):
        raise MarketError(code)
    return info


def _read(root: Path) -> bytes:
    path = root / "markets" / "local-catalog.json"
    try:
        info = _regular(path, _INVALID)
        if info.st_size > _LIMIT:
            raise MarketError(_INVALID)
        with path.open("rb") as stream:
            if not os.path.samestat(info, os.fstat(stream.fileno())):
                raise MarketError(_STALE)
            data = stream.read(_LIMIT + 1)
        if len(data) != info.st_size:
            raise MarketError(_STALE)
        return data
    except FileNotFoundError:
        raise MarketError("LOCAL_MARKETS_NOT_CONFIGURED") from None
    except OSError:
        raise MarketError(_UNAVAILABLE) from None


def _digest(raw: bytes) -> str:
    return hashlib.sha256(raw).hexdigest()


def _check_operations(market, scope):
    # Validate the native projection. Only Replay determines market state,
    # fee coverage and delivery availability from the historical inputs.
    status, operations = market["status"], market["operations"]
    if status not in ("FRESH", "STALE", "MISSING", "REOPEN_REQUIRED", "CLOSED", "HALTED"):
        raise MarketError(_UNAVAILABLE)
    for state in operations.values():
        if (not isinstance(state, dict) or set(state) != _FLAGS | {"reason"}
                or not isinstance(state["reason"], str)
                or any(type(state[k]) is not bool for k in _FLAGS)):
            raise MarketError(_UNAVAILABLE)

    configured = operations["BACKTEST"]["configured"]
    available = "READY" if status == "FRESH" else status
    execution = operations["BACKTEST"]["reason"]
    if configured and execution != available and not (
            status == "FRESH" and execution in ("FEE_UNAVAILABLE", "DELIVERY_UNAVAILABLE")):
        raise MarketError(_UNAVAILABLE)
    if not configured:
        execution = "NOT_CONFIGURED"
    paper = scope == "PAPER"
    expected = {
        "OBSERVE": (True, True, True, available),
        "BACKTEST": (True, configured, True, execution),
        "PAPER": (True, configured, paper, "PAPER_PERMISSION_REQUIRED" if configured and not paper else execution),
        "LIVE": (False, False, False, "LOCAL_ONLY"),
    }
    for op, (supported, installed, authorized, reason) in expected.items():
        if operations[op] != dict(supported=supported, configured=installed, authorized=authorized,
                                  ready=reason == "READY", reason=reason):
            raise MarketError(_UNAVAILABLE)


def _check(report, pin, scope):
    # Fail closed on schema drift. The public response must never expose
    # a private profile, strategy, execution report, wallet or account.
    sources = report.get("schema") == "local-market-capabilities/2"
    fields = _MARKET | {"name", "data_source", "provider"} if sources else _MARKET
    if (set(report) != _KEYS or not sources and report["schema"] != "local-market-capabilities/1"
            or report["scope"] != scope or report["catalog_sha256"] != pin
            or not isinstance(report["markets"], list) or not 1 <= len(report["markets"]) <= 64):
        raise MarketError(_UNAVAILABLE)
    body = {k: v for k, v in report.items() if k != "capabilities_sha256"}
    digest = _digest(json.dumps(body, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode())
    if report["capabilities_sha256"] != digest:
        raise MarketError(_UNAVAILABLE)
    ids, routes, usage, definitions = set(), set(), {}, {}
    for market in report["markets"]:
        if (not isinstance(market, dict) or set(market) != fields
                or not all(isinstance(market[k], str) and market[k] for k in _MARKET - {"native", "operations"})
                or not _PIN.fullmatch(market["terms_sha256"])
                or market["native"] is not None and not isinstance(market["native"], str)
                or not isinstance(market["operations"], dict)
                or set(market["operations"]) != {"OBSERVE", "BACKTEST", "PAPER", "LIVE"}):
            raise MarketError(_UNAVAILABLE)
        key = (market["venue"], market["listing"])
        if sources:
            provider = market["provider"]
            source = market["data_source"]
            definition = (market["terms_sha256"], market["name"])
            if (any(not isinstance(v, str) or not v or v.strip() != v or len(v.encode()) > 128
                    for v in (source, provider, market["name"]))
                    or usage.setdefault(source, provider) != provider
                    or definitions.setdefault(key, definition) != definition):
                raise MarketError(_UNAVAILABLE)
            key += (source,)
        if market["id"] in ids or key in routes:
            raise MarketError(_UNAVAILABLE)
        ids.add(market["id"])
        routes.add(key)
        _check_operations(market, scope)


def _call(program_root, data_root, paper, expected, selection):
    root = Path(data_root)
    data = _read(root)
    result = _run_catalog(program_root, data, paper, expected, selection)
    if data != _read(root):
        raise MarketError(_STALE)
    return result


def _canonical_sha(value):
    return _digest(json.dumps(value, ensure_ascii=False, sort_keys=True, allow_nan=False,
                              separators=(",", ":")).encode())


def _check_selection(data, selection, delivery, report):
    """Rebuild the exact catalog request hashed by Replay, including private bindings."""
    market_id, action = selection
    entry, = (item for item in json.loads(data)["markets"] if item["id"] == market_id)
    ref = entry["reference"]
    at = ref["as_of_ns"]
    cash = ref["schema"] == "local-depth-inspection/1"

    def require(ok):
        if not ok:
            raise MarketError(_UNAVAILABLE)

    require(type(at) is int and (cash or ref["schema"] == "local-session-inspection/1"))
    if cash:
        binding = ref["binding"]
        terms, = (row for row in ref["listings"]
                  if row["venue"] == binding["venue"] and row["listing"] == binding["instrument"]
                  and row["native"] == ref["rows"][-1]["native"]
                  and row["from_ns"] <= at < row["until_ns"] and row["available_ns"] <= at)
    else:
        terms = ref["terms"]
    if action == "OBSERVE":
        require(delivery is None and report["schema"] == (
            "local-depth-observation/1" if cash else "local-session-observation/1"))
        require(type(report["as_of_ns"]) is int and report["as_of_ns"] == at
                and report["input_sha256"] == _canonical_sha(ref)
                and report["effective_operations"] == ["OBSERVE"])
        if cash:
            require(report["binding"] == binding and report["terms"] == terms
                    and report["rules_digest"] == _canonical_sha(terms))
        else:
            require(report["status"] == "FRESH" and report["terms_sha256"] == _canonical_sha(terms))
        return

    profile = entry["simulation"]
    book = report["portfolio"]
    if cash:
        request = dict(profile, schema="local-cash-run/3", mode=action, listings=ref["listings"],
                       rows=ref["rows"], as_of_ns=at)
        desc = report["checkpoint"]["state"]["config"]["descriptor"]
        require(delivery is None and report["schema"] == "local-cash-result/3"
                and report["status"] == "COMPLETE" and report["mode"] == desc["mode"] == action
                and report["input_sha256"] == _canonical_sha(request)
                and report["terms_sha256"] == _canonical_sha(terms)
                and desc["instrument"] == terms["listing"] and desc["venue"] == terms["venue"]
                and book["base_asset"] == terms["base"] and book["quote_asset"] == terms["quote"])
        return

    # catalog_program appends a CLOCK only when the reference cut is later
    # than the final BOOK. Settlement clocks form a separate, pinned history.
    events = [dict(row, type="BOOK") for row in ref["rows"]]
    if events and events[-1]["visible_ns"] < at:
        events.append(dict(type="CLOCK", at_ns=at))
    program = dict(schema="local-covered-program/2", source=profile["source"], model=profile["model"],
                   account=dict(profile["account"], mode=action), bindings=profile["bindings"], events=events)
    pin = _canonical_sha(program)
    if delivery is not None:
        clocks = list(delivery[1])
        # Retrying the witnessed cut returns the previous report verbatim.
        if clocks[-1] == (clocks[-2] if len(clocks) > 1 else at):
            clocks.pop()
        if clocks:
            pin = _canonical_sha(dict(schema="local-delivery-clocks/1", program=pin, clocks_ns=clocks))
            at = clocks[-1]
    require(report["schema"] == "local-covered-program-result/2" and report["input"] == pin
            and report["status"] in ("PENDING", "COMPLETE") and type(report["as_of_ns"]) is int
            and report["as_of_ns"] == at and book["currency"] == terms["quote"]
            and report["workers"] and all(w["listing"] == terms["listing"] for w in report["workers"]))
    for rows, clock in (("orders", "submitted_ns"), ("fills", "traded_ns")):
        for row in report[rows]:
            require(row["listing"] == terms["listing"] and type(row[clock]) is int and 0 <= row[clock] <= at)
            if rows == "fills":
                require(row["venue"] == terms["venue"])


def _run_catalog(program_root, data, paper, expected, selection, *, delivery=None):
    """Use the same native capability and simulation gates for a frozen in-memory catalog."""
    if not data or len(data) > _LIMIT:
        raise MarketError(_INVALID)
    if type(paper) is not bool:
        raise MarketError(_INVALID)
    if expected is not None and (not isinstance(expected, str) or not _PIN.fullmatch(expected)):
        raise MarketError(_INVALID)
    if selection and (expected is None or len(selection) != 2
                      or selection[1] not in ("OBSERVE", "BACKTEST", "PAPER")
                      or selection[1] == "PAPER" and not paper):
        raise MarketError(_INVALID)
    pin = _digest(data)
    scope = "PAPER" if paper else "RESEARCH"
    command = "--run-local-market" if selection else "--local-market-capabilities"
    if delivery is not None:
        command = "--settle-local-market"
    exe = Path(program_root).resolve() / "bin" / ("myrmeon-replay.exe" if os.name == "nt" else "myrmeon-replay")
    try:
        _regular(exe, _UNAVAILABLE)
        args = [exe, command, pin, scope]
        if expected is not None:
            args.append(expected)
        args.extend(selection)
        if delivery is not None:
            previous, clocks = delivery
            args.extend((previous, *map(str, clocks)))
        p = subprocess.run(args, input=data, capture_output=True, timeout=25,
                           creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        if p.returncode == 1 and not p.stdout and p.stderr.strip() in (b"LOCAL_MARKETS_STALE", b"LOCAL_MARKETS_INVALID"):
            raise MarketError(p.stderr.strip().decode("ascii"))
        if p.returncode or p.stderr or len(p.stdout) > (16 << 20) + 2:
            raise MarketError(_UNAVAILABLE)
        result = json.loads(p.stdout)
        if not isinstance(result, dict):
            raise MarketError(_UNAVAILABLE)
        if selection:
            _check_selection(data, selection, delivery, result)
        else:
            _check(result, pin, scope)
            if expected is not None and result["capabilities_sha256"] != expected:
                raise MarketError(_STALE)
    except MarketError:
        raise
    except (OSError, ValueError, TypeError, IndexError, KeyError, RecursionError, subprocess.SubprocessError):
        raise MarketError(_UNAVAILABLE) from None
    return result


def local_market_capabilities(*, program_root: Path, data_root: Path, paper: bool,
                              expected_sha256: str | None = None) -> dict:
    """Return the capability projection as of each tape's logical cut."""
    return _call(program_root, data_root, paper, expected_sha256, ())


# Public product identity is independent of a strategy's local ticker. The
# binaries supply the installed protocols, bindings and their actual channels.
_PRODUCTS = {
    "binance-spot": ("Binance", "SPOT"),
    "binance-usdm-perp": ("Binance", "PERP"),
    "polymarket": ("Polymarket", "PREDICTION"),
}
_REFERENCE_PRODUCTS = {
    "okx-spot": ("OKX", "SPOT"), "okx-swap": ("OKX", "PERP"),
    "bybit-spot": ("Bybit", "SPOT"), "bybit-linear": ("Bybit", "PERP"),
}
_CHANNEL = {
    "PERP_MARK": "MARK", "PERP_INDEX": "INDEX", "PERP_FUNDING": "FUNDING",
    "INDIVIDUAL_TRADE": "TRADE", "BOOK_SNAPSHOT": "DEPTH", "BOOK_DELTA": "DEPTH",
    "TRADE": "TRADE", "QUOTE": "QUOTE",
}


def _discovery(program, executable, command, schema):
    path = program / "bin" / (executable + (".exe" if os.name == "nt" else ""))
    try:
        _regular(path, _UNAVAILABLE)
        if path.resolve(strict=True) != path:
            return {}
        result = subprocess.run([path, command], stdin=subprocess.DEVNULL, capture_output=True,
                                timeout=5, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        if result.returncode == 0 and len(result.stdout) <= _LIMIT:
            document = json.loads(result.stdout)
            if isinstance(document, dict) and document.get("schema") == schema:
                return document
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError):
        pass
    return {}


def _product_sources(program, errors):
    reader = _discovery(program, "myrmeon-reader", "--market-catalog", "myrmeon-reader-catalog/1")
    public = {}
    for row in reader["wire"] if isinstance(reader.get("wire"), list) else ():
        if not isinstance(row, dict) or not isinstance(row.get("channels"), list):
            continue
        protocol = row.get("wire_protocol")
        channels = {_CHANNEL[c] for c in row["channels"] if isinstance(c, str) and c in _CHANNEL}
        if isinstance(protocol, str) and channels:
            limit = row.get("max_depth")
            if type(limit) is not int or limit <= 0 or "DEPTH" not in channels:
                channels.discard("DEPTH")
                limit = None
            public[protocol] = channels, limit
    if not public:
        errors.append("READER_UNAVAILABLE")
    for protocol, (channels, limit) in public.items():
        venue, product = _PRODUCTS.get(protocol, (protocol, "UNKNOWN"))
        yield protocol, venue, product, "adapter", sorted(channels), limit

    interval = _discovery(program, "examples/interval", "catalog", "myrmeon-interval/1")
    series = interval.get("public_series")
    if (interval.get("send") is not False or not isinstance(series, dict)
            or series.get("execution_authority") is not False or not isinstance(series.get("bindings"), list)):
        errors.append("REFERENCE_UNAVAILABLE")
        return
    references = {}
    for binding in series["bindings"]:
        if not isinstance(binding, str):
            continue
        parts = binding.split("/")
        if len(parts) < 4 or parts[2] != "{symbol}" or parts[3] not in ("TRADE", "QUOTE"):
            continue
        protocol, product = parts[:2]
        # Binance bindings are already in the direct public Reader projection.
        if protocol in public or protocol == "binance-usdm" and "binance-usdm-perp" in public:
            continue
        references.setdefault((protocol, product), set()).add(parts[3])
    for (protocol, product), fields in references.items():
        venue = _REFERENCE_PRODUCTS.get(protocol, (protocol, product))[0]
        yield protocol, venue, product, "reference", sorted(fields), None


_NEXT = {
    "SELECT_INSTRUMENT": "SELECT_INSTRUMENT", "SELECT_PERIOD": "SELECT_PERIOD",
    "INSTRUMENT_INVALID": "SELECT_INSTRUMENT", "GAMMA_BINDING_REQUIRED": "CONFIGURE_RULES",
    "REFERENCE_ONLY": "SELECT_INSTRUMENT", "COVERAGE_MISSING": "IMPORT_DATA",
    "ENGINE_INPUT_REQUIRED": "MAP_INPUT", "RULES_REQUIRED": "CONFIGURE_RULES",
    "NOT_SUBSCRIBED": "SUBSCRIBE", "STOPPED": "SUBSCRIBE", "PAUSED": "RESUME",
    "PAPER_PERMISSION_REQUIRED": "CHECK_ACCESS", "NO_AUTHORIZATION": "CHECK_ACCESS",
    "NOT_CONFIGURED": "CHECK_ACCOUNT", "ACCOUNT_RESTRICTED": "CHECK_ACCOUNT", "MIXED": "CHECK_ACCOUNT",
    "ACCOUNTS_UNAVAILABLE": "CHECK_ACCOUNT", "PRIVATE_ACCOUNTS_HIDDEN": "NONE",
    "READY": "NONE", "RECEIVING": "NONE", "NOT_SUPPORTED": "NONE", "LOCAL_ONLY": "NONE",
    "SCOPED": "CHECK_ACCOUNT", "FEE_UNAVAILABLE": "CONFIGURE_RULES",
    "DELIVERY_UNAVAILABLE": "CONFIGURE_RULES", "ENGINE_UNAVAILABLE": "MAP_INPUT",
}


def _cap(supported, configured=None, authorized=None, ready=False, reason="NOT_CONFIGURED"):
    return dict(supported=supported, configured=configured, authorized=authorized, ready=ready, reason=reason,
                next_action=_NEXT.get(reason, "CHECK_FEED"))


@contextmanager
def _siblings(*names):
    """Pin imports to the package containing this SDK, including relative imports."""
    package = ModuleType("_market_registry_" + uuid4().hex)
    package.__path__ = []
    loaded = [package.__name__]
    sys.modules[package.__name__] = package
    try:
        for name in names:
            path = Path(__file__).parent / (name + ".py")
            if path.resolve(strict=True) != path:
                raise ImportError
            spec = importlib.util.spec_from_file_location(package.__name__ + "." + name, path)
            if not spec or not spec.loader:
                raise ImportError
            module = importlib.util.module_from_spec(spec)
            loaded.append(spec.name)
            sys.modules[spec.name] = module
            setattr(package, name, module)
            spec.loader.exec_module(module)
        yield package
    finally:
        for key in reversed(loaded):
            sys.modules.pop(key, None)


def market_selection(params):
    if params == {}:
        return None, None, None
    if (not isinstance(params, dict) or set(params) not in (
            {"source_id", "instrument"}, {"source_id", "instrument", "start_ns", "end_ns"})):
        raise MarketError("PARAMS_INVALID")
    key, instrument = params["source_id"], params["instrument"]
    if (type(key) is not str or not re.fullmatch(r"(?:adapter|reference|local):[a-zA-Z0-9._:/-]{1,128}", key)
            or type(instrument) is not str or not re.fullmatch(r"[a-zA-Z0-9._:/-]{1,128}", instrument)):
        raise MarketError("PARAMS_INVALID")
    period = None
    if "start_ns" in params:
        start, end = params["start_ns"], params["end_ns"]
        if (not all(type(v) is str and re.fullmatch(r"0|[1-9][0-9]{0,18}", v) for v in (start, end))
                or not int(start) < int(end) < 2**63):
            raise MarketError("PARAMS_INVALID")
        period = dict(start_ns=start, end_ns=end)
    return key, instrument, period


def _feed_spec(caps, protocol, compiled, limit):
    cap = caps.get(protocol, {})
    channels = sorted(set(compiled).intersection(cap.get("channels", ())))
    # Presets are suggestions. Intersect the installed Reader limit with
    # the archive format supported here, retaining no book option without both.
    maximum = min(limit, cap["max_depth"]) if "DEPTH" in channels and limit and cap.get("max_depth") else None
    if not maximum and "DEPTH" in channels:
        channels.remove("DEPTH")
    depths = [d for d in cap.get("depths", ()) if d <= (maximum or 1)]
    return channels, depths, list(cap.get("transport", ())), maximum


def market_subscription(*, program_root, data_root, request, before_action=None):
    """Dispatch one explicit public feed request. No implicit start, profile or endpoint."""
    keys = {"action", "source_id", "instrument", "channels", "depth", "consumer"}
    if (not isinstance(request, dict)
            or set(request) not in (keys, keys | {"expected_capture_id"})
            or "expected_capture_id" in request and request["action"] != "STOP_RECORD"
            or request["action"] not in ("CHECK", "SUBSCRIBE", "PAUSE", "RESUME", "STOP", "RECORD", "STOP_RECORD")
            or type(request["channels"]) is not list or not 1 <= len(request["channels"]) <= 8
            or any(type(x) is not str for x in request["channels"])
            or len(set(request["channels"])) != len(request["channels"])
            or type(request["depth"]) is not int or type(request["consumer"]) is not str
            or not re.fullmatch("desktop|reader-[1-8]", request["consumer"])):
        raise MarketError("PARAMS_INVALID")
    key, _, _ = market_selection({k:request[k] for k in ("source_id", "instrument")})
    kind, protocol = key.split(":", 1)
    if not (kind == "adapter" and protocol in _PRODUCTS or kind == "reference" and protocol in _REFERENCE_PRODUCTS):
        raise MarketError("PARAMS_INVALID")
    program = Path(program_root).resolve()
    try:
        with _siblings("myrmeon_subscriptions") as modules:
            feeds = modules.myrmeon_subscriptions
            # Detaching remains possible if discovery has since gone offline.
            if request["action"] not in ("PAUSE", "STOP", "STOP_RECORD"):
                installed = {k + ":" + p: (c, limit) for p, _, _, k, c, limit in _product_sources(program, [])}
                fields, _, _, maximum = _feed_spec(feeds.capabilities(), protocol, *installed.get(key, ([], None)))
                if not set(request["channels"]) <= set(fields) or not 1 <= request["depth"] <= (maximum or 1):
                    raise MarketError("PARAMS_INVALID")
            try:
                return feeds.command(program, Path(data_root), request, before_action=before_action)
            except feeds.SubscriptionError as exc:
                code = getattr(exc, "code", "")
                raise MarketError(code if re.fullmatch("[A-Z0-9_]{1,80}", code) else "PUBLIC_FEED_UNAVAILABLE") from None
    except MarketError:
        raise
    except Exception:
        raise MarketError("PUBLIC_FEED_UNAVAILABLE") from None


def _route_id(source, venue):
    # An unrelated provider using the same ticker is never evidence for a venue.
    for kind, routes in (("adapter", _PRODUCTS), ("reference", _REFERENCE_PRODUCTS)):
        for protocol, (name, _) in routes.items():
            key = kind + ":" + protocol
            if source in (key, protocol) and (not venue or venue.lower() in (name.lower(), protocol)):
                return key
    return None


def _local_profiles(program, data, paper):
    catalog = local_market_capabilities(program_root=program, data_root=data, paper=paper)
    originals = _read(data)
    if _digest(originals) != catalog["catalog_sha256"]:
        raise MarketError(_STALE)
    references = {entry["id"]:entry["reference"] for entry in json.loads(originals)["markets"]}
    bindings = {}
    for item in catalog["markets"]:
        ref = references[item["id"]]
        item["symbol"] = (item["base"] if item["model"] == "cash-security/1"
                          else item["base"] + "/" + item["quote"])
        rows = ref["rows"]
        item["period"] = None
        if not rows:
            continue
        clock = "occurred_at_ns" if "binding" in ref else "occurred_ns"
        visible = "available_at_ns" if "binding" in ref else "visible_ns"
        if rows[-1][visible] <= ref["as_of_ns"] and rows[0][clock] < rows[-1][clock]:
            item["period"] = dict(start_ns=str(rows[0][clock]), end_ns=str(rows[-1][clock]))
        if "provider" in item:
            key = (item["provider"], item["venue"], item["listing"], item["data_source"],
                   item["model"], item["native"], _canonical_sha(rows))
            bindings[key] = item
    return catalog, bindings


def enrich_imports(sdk, data_root, rows, *, program=None, bindings=None):
    """Relate exact registered inputs. A verified file alone is not an engine binding."""
    root = Path(data_root) / "markets" / "imports"
    if bindings is None and program and any(row["status"] == "NORMALIZED" for row in rows):
        try:
            _, bindings = _local_profiles(program, data_root, False)
        except MarketError:
            pass
    remaining = 64 * _LIMIT
    for item in rows:
        item.update(integrity="UNKNOWN", usable=False, source_id=None, instrument=item.get("symbol") or "",
                    channels=[], gaps=None)
        try:
            key = item["receipt_sha256"]
            revision, receipt = sdk.active_receipt(root, key)
            route = receipt.get("route", {})
            if (revision != item["revision"] or any(receipt.get(k) != item.get(k)
                    for k in ("provider", "symbol", "status", "first_ns", "last_ns", "raw_sha256"))
                    or receipt.get("count", 0) != item["rows"]
                    or any(route.get(k) != item.get(k) for k in ("source", "venue", "listing"))):
                raise ValueError
            item["source_id"] = _route_id(route.get("source"), route.get("venue"))
            quality = receipt.get("quality") or {}
            channel = quality.get("kind") or ("DEPTH" if receipt.get("schema") == "local-quote-import/1" else None)
            item["channels"] = [channel] if channel else []
            # Directory refreshes must not hash an unbounded archive on every poll.
            size = sum(_regular(root / pin, _INVALID).st_size for pin in
                       (receipt.get(k) for k in ("raw_sha256", "mapping_sha256", "rows_sha256"))
                       if pin is not None and _PIN.fullmatch(pin))
            if size > remaining:
                continue
            remaining -= size
            sdk.verify_archived_inputs(root, receipt)
            sdk.check_active_revisions(root, {key:revision})
            item["integrity"] = "VERIFIED"
            # Local aliases can be reused on different listings. Require the archive
            # hash of the complete normalized tape and the exact native profile.
            if bindings and receipt.get("schema") == "local-quote-import/1" and item["status"] == "NORMALIZED":
                target = bindings.get((item["provider"], item["venue"], item["listing"], item["source"],
                                       receipt["model"], receipt["native"], receipt["rows_sha256"]))
                if target:
                    item.update(source_id="local:" + target["id"], instrument=target["symbol"],
                                usable=bool(target["period"] and target["operations"]["BACKTEST"]["ready"]
                                            and target["period"] == dict(start_ns=item["first_ns"], end_ns=item["last_ns"])))
        except (KeyError, TypeError, ValueError, AttributeError, OSError, RecursionError):
            item["integrity"] = "INVALID"


def _imports(data, selection, errors, bindings):
    root = data / "markets" / "imports"
    if not root.exists():
        return []
    try:
        if root.resolve() != root:
            raise ValueError
        with _siblings("myrmeon_source_archive", "myrmeon_data_catalog") as modules:
            sdk = modules.myrmeon_data_catalog
            query = "" if (selection[0] or "").startswith("local:") else selection[1] or ""
            page = sdk.manage_imports(root, dict(action="list", query=query, offset=0,
                                                  limit=50, trashed=False))
            if page["next_offset"] is not None:
                errors.append("IMPORTS_TRUNCATED")
            rows = page["items"]
            enrich_imports(sdk, data, rows, bindings=bindings)
            return [dict(kind="import", start_ns=r["first_ns"], end_ns=r["last_ns"], events=r["rows"],
                         **{k:r[k] for k in ("receipt_sha256","source_id","instrument","integrity",
                                              "channels","gaps","usable","status")}) for r in rows]
    except Exception:
        errors.append("IMPORTS_UNAVAILABLE")
        return []


def _overview_accounts(rows, venue, product):
    accounts = []
    for row in rows:
        if (not isinstance(row, dict) or row.get("venue") != venue.lower() or row.get("environment") != "LIVE"
                or row.get("product") not in (("PREDICTION_CLAIM", "PREDICTION") if product == "PREDICTION" else (product,))):
            continue
        name = row.get("account_id")
        if not isinstance(name, str) or not re.fullmatch("[a-z0-9_-]{1,64}", name):
            continue
        control = row.get("service_control") or {}
        state = row.get("service_status", "control_unavailable")
        send = control.get("send_control")
        grant = row.get("trading_authorized")
        # Local send authorization does not imply a connected exchange. A
        # credential registration by itself is not permission to send.
        if type(grant) is not bool:
            grant = True if send == "AUTHORIZED" else None
        scoped = control.get("recovery_basis") == "ORDER_RESERVES_RETAINED"
        configured = row.get("credential_state") == "CONFIGURED"
        ready = (configured and state == "available" and grant is True and send == "AUTHORIZED"
                 and control.get("stopped") is False and control.get("gateway_stopped") is False
                 and control.get("account_sync_ready") is True and row.get("market_data_disconnected") is False
                 and control.get("personal_review_ready" if scoped else "economic_restore_complete") is True)
        reason = row.get("database_issue") or row.get("detail")
        accounts.append(dict(name=name, service_status=state,
                             read_status="MATCHED" if control.get("account_sync_ready") is True else "UNVERIFIED",
                             trading_authorized=grant, send_control=send,
                             configured=configured, reader_offline=row.get("market_data_disconnected"),
                             reason=reason if isinstance(reason, str) and re.fullmatch("[A-Z0-9_]{1,80}", reason) else None,
                             ready=ready, scoped=scoped))
    return accounts


def _live_capability(accounts, error):
    if error:
        return _cap(True, reason=error)
    if not accounts:
        return _cap(True, False, None, False, "NOT_CONFIGURED")
    # Never combine configuration, a grant and a running writer across aliases.
    def common(key):
        values = {a[key] for a in accounts}
        return values.pop() if len(values) == 1 else None
    if len({(a["ready"], a["configured"], a["trading_authorized"], a["scoped"], a.get("recent_price"))
            for a in accounts}) > 1:
        return _cap(True, common("configured"), common("trading_authorized"), common("ready"), "MIXED")
    grant = common("trading_authorized")
    if common("ready"):
        reason = "SCOPED" if any(a["scoped"] for a in accounts) else "READY"
    elif not common("configured"):
        reason = "NOT_CONFIGURED"
    elif grant is False and not any(a["send_control"] for a in accounts):
        reason = "NO_AUTHORIZATION"
    elif all(a["reason"] == "NO_RECENT_PRICE" for a in accounts):
        reason = "NO_RECENT_PRICE"
    else:
        reason = "ACCOUNT_RESTRICTED"
    return _cap(True, common("configured"), grant, common("ready"), reason)


def _native_prediction(program):
    # Public prediction feeds also ship in research-only builds. Reader
    # discovery alone does not prove that the installed execution path exists.
    try:
        record = program / "docs" / "BUILD-PROVENANCE.json"
        if _regular(record, _UNAVAILABLE).st_size > 8 * _LIMIT:
            return False
        build = json.loads(record.read_text(encoding="utf-8-sig"))
        features = build["build"]["cargo_features"]
        if not isinstance(features, list) or not all(isinstance(item, str) for item in features):
            return False
        if "myrmeon-runtime/polymarket-native" not in ",".join(features).split(","):
            return False
        for name in ("myrmeon-control", "myrmeon-trading-service"):
            _regular(program / "bin" / (name + (".exe" if os.name == "nt" else "")), _UNAVAILABLE)
        return True
    except (OSError, ValueError, TypeError, KeyError):
        return False


def _engine(program, executable):
    path = program / "bin" / (executable + (".exe" if os.name == "nt" else ""))
    try:
        return _regular(path, _UNAVAILABLE).st_size > 0 and path.resolve(strict=True) == path
    except (ValueError, OSError):
        return False


def _stored_window(datasets, key, symbol, period):
    for row in datasets:
        if (row["source_id"] != key or row["instrument"] != symbol or row["integrity"] != "VERIFIED"
                or row.get("gaps") or row.get("recording") or row.get("status", "NORMALIZED") != "NORMALIZED"):
            continue
        start, end = row["start_ns"], row["end_ns"]
        if (start and end and int(start) <= int(period["start_ns"]) and int(period["end_ns"]) <= int(end)):
            return True
    return False


def _observed(rows, selected, active, reference, problem):
    phases = [row["phase"] if set(row["attached"]) - set(row["paused"]) else "PAUSED"
              for row in rows if row["phase"] != "STOPPED" and row["attached"]]
    # A distinct channel or depth cannot repair a different subscription.
    status = (phases[0] if len(set(phases)) == 1 else "MIXED" if phases else "NOT_SUBSCRIBED")
    if not active:
        reason = "PUBLIC_FEED_UNAVAILABLE"
    elif not selected:
        reason = "REFERENCE_ONLY" if reference else "SELECT_INSTRUMENT"
    else:
        reason = problem or status
    result = _cap(True, active and not problem, True, reason == "RECEIVING", reason)
    if reason == "MIXED":
        result["next_action"] = "CHECK_FEED"
    return result, problem or status


def _capture_view(row, *, desktop):
    record = {k:row[k] for k in (
        "source_id", "instrument", "integrity", "gaps", "capture_id", "channels", "events",
        "recorded_bytes", "limit_bytes", "depth", "recording", "environment")}
    for field in ("start_ns", "end_ns"):
        record[field] = str(row[field]) if row.get(field) is not None else None
    if desktop and row["recording"] is False and row.get("revision") and row.get("key"):
        record.update(key=row["key"], revision=row["revision"])
    return dict(kind="capture", usable=False, **record)


def desktop_capture_archive(data_root, request=None):
    """Only a reviewed public capture can be changed. Never accept a file path."""
    try:
        with _siblings("myrmeon_subscriptions") as modules:
            feeds = modules.myrmeon_subscriptions
            try:
                if request is None:
                    return dict(items=[_capture_view(row, desktop=True) for row in feeds.capture_trash(data_root)])
                return feeds.capture_manage(data_root, request)
            except feeds.SubscriptionError as exc:
                raise MarketError(exc.code) from None
    except MarketError:
        raise
    except (OSError, KeyError, TypeError, ValueError):
        raise MarketError("CAPTURE_UNAVAILABLE") from None


def _directory_feeds(program, data, errors, chosen, instrument, *, desktop):
    caps, states, records, problem, predictions = {}, [], [], None, []
    try:
        with _siblings("myrmeon_subscriptions") as modules:
            feeds = modules.myrmeon_subscriptions
            caps = feeds.capabilities()
            try:
                predictions = feeds.prediction_instruments(program, data)
            except (OSError, ValueError, TypeError, RecursionError, subprocess.SubprocessError):
                errors.append("GAMMA_BINDING_REQUIRED")
            verified = {row["instrument"] for row in predictions}
            if chosen and not chosen.startswith("local:") and chosen.split(":", 1)[1] in caps:
                try:
                    feeds.resolve(data, dict(source_id=chosen, instrument=instrument, channels=["QUOTE"], depth=1))
                    if chosen == "adapter:polymarket" and instrument not in verified:
                        problem = "GAMMA_BINDING_REQUIRED"
                except feeds.SubscriptionError as exc:
                    problem = exc.code
            # Never include files, endpoints, account or host metadata.
            for row in feeds.snapshot(data):
                states.append({k:row[k] for k in (
                    "source_id", "instrument", "channels", "depth", "phase", "consumers", "attached", "paused",
                    "last_received_at_ns", "gaps", "reconnects", "events", "error", "recording", "recorded_events",
                    "recorded_bytes", "limit_bytes", "capture_id", "key", "environment") if k in row})
                try:
                    current = feeds.resolve(data, row)
                    states[-1]["configured"] = (current["key"] == row["key"]
                                                 and current["environment"] == row["environment"]
                                                 and (row["source_id"] != "adapter:polymarket"
                                                      or row["instrument"] in verified))
                except feeds.SubscriptionError:
                    states[-1]["configured"] = False
                if states[-1].get("last_received_at_ns") is not None:
                    states[-1]["last_received_at_ns"] = str(row["last_received_at_ns"])
                if desktop and row.get("latest"):
                    states[-1]["latest"] = {k:row["latest"].get(k) for k in
                                            ("channel", "payload", "received_at_ns", "occurred_at_ns", "sequence")}
            # Receipt bounds belong to the capture. A shared Reader can predate it
            # and continue after it stops. Reuse the directory's existing archive read.
            active = {row["capture_id"]: row for row in states if row["recording"]}
            for row in feeds.captures(data):
                record = _capture_view(row, desktop=desktop)
                state = active.get(row["capture_id"])
                if state and all(row[k] == state[k] for k in (
                        "source_id", "instrument", "channels", "depth", "environment")):
                    state.update(recorded_first_ns=record["start_ns"], recorded_last_ns=record["end_ns"])
                records.append(record)
    except Exception:
        errors.append("PUBLIC_FEED_UNAVAILABLE")
    return caps, states, records, problem, predictions


# Same five-second local observation window as the public subscription view.
# Neither the observation nor this display threshold authorizes execution.
_READER_WINDOW_NS = 5_000_000_000
_PRICE_CHANNELS = ("QUOTE", "BOOK_SNAPSHOT", "BOOK_DELTA")


def _reader_observations(rows, accounts, venue, product, symbol):
    now = time.time_ns()
    aliases = {a["name"] for a in accounts}
    products = ("PREDICTION_CLAIM", "PREDICTION") if product == "PREDICTION" else (product,)
    routes = {venue.lower()}
    if venue == "Binance":
        routes.add("binance-spot" if product == "SPOT" else "binance-usdm")
    observations = []
    for row in rows:
        if (not isinstance(row, dict) or row.get("account_id") not in aliases
                or row.get("environment") != "LIVE" or row.get("venue") != venue.lower()
                or row.get("product") not in products):
            continue
        for stream in row.get("market_reader_rows") or []:
            if (not isinstance(stream, dict) or stream.get("venue") not in routes
                    or stream.get("product") not in products or (symbol and stream.get("symbol") != symbol)):
                continue
            at = stream.get("received_at_ns")
            age = now - int(at) if isinstance(at, str) and re.fullmatch("[1-9][0-9]{0,18}", at) else -1
            quality = stream.get("quality")
            if stream.get("book_gap") is True or quality == "GAP":
                state = "GAP"
            elif age < 0 or stream.get("book_gap") is not False or not stream.get("channel"):
                state = "UNKNOWN"
            elif quality == "PARTIAL":
                state = "PARTIAL"
            elif quality != "COMPLETE":
                state = "UNKNOWN"
            else:
                state = "RECENT" if age < _READER_WINDOW_NS else "STALE"
            observations.append(dict(account=row["account_id"], state=state,
                expires_at_ns=str(int(at) + _READER_WINDOW_NS) if state == "RECENT" else None,
                **{k:stream.get(k) for k in ("symbol", "alias", "channel", "strategies", "session", "gaps",
                                              "open_gaps", "delivery_ms", "reader_input_ns", "received_at_ns")}))
    return observations


def market_overview(*, program_root, data_root, paper, account_rows=None, accounts_error=None, selection=None):
    """Read-only directory. Only the desktop can supply its private account projection."""
    chosen, instrument, window = market_selection({} if selection is None else selection)
    program, data = Path(program_root).resolve(), Path(data_root)
    errors, markets, sources = [], [], []
    if account_rows is None and accounts_error is None:
        accounts_error = "PRIVATE_ACCOUNTS_HIDDEN"
    if accounts_error:
        account_rows = []
    caps, states, datasets, problem, predictions = _directory_feeds(
        program, data, errors, chosen, instrument, desktop=accounts_error != "PRIVATE_ACCOUNTS_HIDDEN")
    catalog, bindings, local_error = None, {}, None
    try:
        catalog, bindings = _local_profiles(program, data, paper)
    except MarketError as exc:
        local_error = exc.code if exc.code in (_INVALID, _STALE, _UNAVAILABLE, "LOCAL_MARKETS_NOT_CONFIGURED") else _UNAVAILABLE
    datasets.extend(_imports(data, (chosen, instrument), errors, bindings))
    result = dict(schema="market-overview/1", markets=markets, sources=sources, discovery_errors=errors,
                  datasets=datasets, local_error=local_error, accounts_error=accounts_error)
    disabled = _cap(False, False, False, False, "NOT_SUPPORTED")
    replay = _engine(program, "myrmeon-replay")
    simulator = _engine(program, "myrmeon-sim-venue")
    for protocol, venue, product, kind, fields, limit in _product_sources(program, errors):
        adapter = kind == "adapter" and protocol in _PRODUCTS
        accounts = _overview_accounts(account_rows or [], venue, product) if adapter else []
        key = kind + ":" + protocol
        executable = adapter and (protocol != "polymarket" or _native_prediction(program))
        symbol = instrument if chosen == key else None
        selected = window if symbol else None
        channels, depths, transport, maximum = _feed_spec(caps, protocol, fields, limit)
        active = bool(channels and depths and transport)
        subscriptions = [s for s in states if s["source_id"] == key]
        matching = [s for s in subscriptions if s["configured"] and (not symbol or s["instrument"] == symbol)]
        observe, feed_status = _observed(matching, symbol, active, not adapter, problem if symbol else None)
        # Generic capture bytes and imported tables are not registered Replay inputs.
        # Only a matching, compiled simulation profile can mark a study runnable.
        study = ("ENGINE_UNAVAILABLE" if not replay else "SELECT_INSTRUMENT" if not symbol
                 else "SELECT_PERIOD" if not selected
                 else "ENGINE_INPUT_REQUIRED" if _stored_window(datasets, key, symbol, selected)
                 else "COVERAGE_MISSING")
        simulation = ("PAPER_PERMISSION_REQUIRED" if not paper else "ENGINE_UNAVAILABLE" if not simulator
                      else "SELECT_INSTRUMENT" if not symbol else "RULES_REQUIRED" if observe["ready"]
                      else observe["reason"])
        backtest = _cap(True, False, True, False, study) if adapter else disabled
        # Operator visibility into local Replay is not a strategy authorization.
        practice = _cap(True, False, None if paper else False, False, simulation) if adapter else disabled
        observations = _reader_observations(account_rows or [], accounts, venue, product, symbol) if accounts else []
        if symbol:
            # Only a complete local price for this account and instrument can
            # narrow its readiness. Never infer a grant from a receipt.
            covered = {r["account"] for r in observations if r["symbol"] == symbol
                       and r["channel"] in _PRICE_CHANNELS and r["state"] == "RECENT"}
            for account in accounts:
                account["recent_price"] = account["name"] in covered
                if account["ready"] and not account["recent_price"]:
                    account.update(ready=False, reason="NO_RECENT_PRICE")
        live = _live_capability(accounts, accounts_error) if executable else disabled
        if live["ready"] and not symbol:
            live = _cap(True, live["configured"], live["authorized"], False, "SELECT_INSTRUMENT")
        operations = dict(OBSERVE=observe, BACKTEST=backtest, PAPER=practice, LIVE=live)
        latest = max((int(r["last_received_at_ns"]) for r in matching if r.get("last_received_at_ns")), default=None)
        sources.append(dict(id=key, name=protocol, kind="public" if adapter else "reference", venue=venue,
                            readers=observations, subscriptions=subscriptions, depths=depths, subscribable=active,
                            **({"max_depth": maximum} if maximum is not None else {}),
                            instruments=predictions if key == "adapter:polymarket" else [],
                            provider=venue, product=product, symbol=symbol, fields=channels or fields,
                            transport=transport, status=feed_status, as_of_ns=str(latest) if latest else None))
        markets.append(dict(id=key, venue=venue, product=product, symbol=symbol, kind=kind if adapter else "reference",
                            operations=operations, sources=[key], accounts=accounts))
    if catalog is None:
        return result
    if catalog["scope"] != ("PAPER" if paper else "RESEARCH"):
        raise MarketError(_INVALID)
    result["capabilities_sha256"] = catalog["capabilities_sha256"]
    for item in catalog["markets"]:
        key = "local:" + item["id"]
        product = {"cash-security/1": "SECURITY", "cash-fx/1": "FX", "cash-spot/1": "SPOT"}.get(item["model"], "UNKNOWN")
        symbol, venue, period = item["symbol"], item["venue"], item["period"]
        operations = {op:dict(state, next_action=_NEXT.get(state["reason"], "CHECK_FEED"))
                      for op, state in item["operations"].items()}
        study = operations["BACKTEST"]
        if study["ready"]:
            # The local engine always runs the exact pinned profile, never an arbitrary slice.
            reason = ("SELECT_INSTRUMENT" if chosen != key or instrument != symbol
                      else "SELECT_PERIOD" if window is None else "COVERAGE_MISSING" if period != window else None)
            if reason:
                operations["BACKTEST"] = _cap(True, True, True, False, reason)
        for op in ("PAPER", "BACKTEST"):
            if operations[op]["reason"] == "NOT_CONFIGURED":
                operations[op]["next_action"] = "CONFIGURE_RULES"
        sources.append(dict(id=key, name=item.get("data_source", item["id"]), provider=item.get("provider", venue),
                            kind="local", venue=venue, product=product, symbol=symbol, fields=["LOCAL"],
                            subscribable=False, subscriptions=[], depths=[], readers=[],
                            transport=["FILE"], status=item["status"], as_of_ns=item["as_of_ns"]))
        markets.append(dict(id=key, venue=venue, product=product, symbol=symbol, kind="local", period=period,
                            operations=operations, sources=[key], accounts=[]))
    return result


def local_opening_quote(*, data_root: Path, catalog_sha256: str, market_id: str, quote: str) -> str | None:
    """Return a single quote-only opening for a pinned local delivery simulation."""
    raw = _read(Path(data_root))
    if _digest(raw) != catalog_sha256:
        raise MarketError(_STALE)
    try:
        entry, = (m for m in json.loads(raw)["markets"] if m["id"] == market_id)
        account = entry["simulation"]["account"]
        funds = account["funds"]
        if account["quote"] != quote or not isinstance(funds, list) or not funds:
            raise MarketError(_UNAVAILABLE)
        # Opening FX inventory would need its own historical valuation.
        if len(funds) != 1 or funds[0]["asset"] != quote:
            return None
        return funds[0]["amount"]
    except (TypeError, KeyError, ValueError, RecursionError):
        raise MarketError(_UNAVAILABLE) from None


_SCALE = 100_000_000


def _require(ok):
    if not ok:
        raise MarketError(_UNAVAILABLE)


def _atoms(value):
    _require(isinstance(value, str) and re.fullmatch(r"-?(?:0|[1-9][0-9]{0,30})(?:\.[0-9]{1,8})?", value))
    whole, _, fraction = value.lstrip("-").partition(".")
    result = (int(whole) * _SCALE + int(fraction.ljust(8, "0"))) * (-1 if value.startswith("-") else 1)
    _require(-(1 << 127) <= result < (1 << 127))
    return result


def _amount(value):
    if value is None:
        return None
    whole, fraction = divmod(abs(value), _SCALE)
    return ("-" if value < 0 else "") + f"{whole}.{fraction:08d}".rstrip("0").rstrip(".")


def _index(rows, key):
    result = {row[key]: row for row in rows}
    _require(len(rows) == len(result))
    return result


def _consume(lots, units):
    cost = fee = 0
    while units:
        lot = lots[0]
        take = min(units, lot["qty"])
        basis = lot["cost"] * take // lot["qty"]
        # Core consumes remaining principal proportionally, but allocates
        # fees against the original fill using cumulative closed quantity.
        closed = lot["delivered"] - lot["qty"]
        fee += (lot["entry_fee"] * (closed + take) // lot["delivered"]
                - lot["entry_fee"] * closed // lot["delivered"])
        cost += basis
        lot["cost"] -= basis
        lot["qty"] -= take
        units -= take
        if not lot["qty"]:
            lots.popleft()
    return cost, fee


def _cash_book(owner, opening, book, fills, orders, pending, lines, base, quote, cut, rate):
    """Compare money held for open orders separately from unsettled deliveries."""
    assets = {asset: dict(opening=opening.get(asset, 0), posted=opening.get(asset, 0),
                          queued=0, payable=0, receivable=0) for asset in (base, quote)}
    executions = {order["id"]: [] for order in orders}
    fees = paid = 0
    for fill in fills:
        key, due = fill["delivery"], fill["value_ns"]
        _require(type(due) is int and due >= fill["traded_ns"] and fill["side"] in ("BUY", "SELL"))
        buy = fill["side"] == "BUY"
        qty, principal, fee = (_atoms(fill[k]) for k in ("qty", "principal", "fee"))
        product = _atoms(fill["price"]) * qty
        _require(qty > 0 and principal > 0 and fee >= 0
                 and principal == ((product + _SCALE - 1) if buy else product) // _SCALE)
        pay, receive = (quote, base) if buy else (base, quote)
        debit, credit = (principal + fee, qty) if buy else (qty, principal - fee)
        _require(credit > 0)
        executions[fill["order"]].append((key, pay, qty, principal, fee, fill["traded_ns"]))
        if due > cut:
            leg = pending.pop(key)
            _require(leg["strategy"] == owner and leg["value_ns"] == due and _atoms(leg["quote_fee"]) == fee
                     and (leg["pay"], leg["receive"]) == (pay, receive)
                     and (_atoms(leg["payable"]), _atoms(leg["receivable"])) == (debit, credit))
            assets[pay]["payable"] += debit
            assets[receive]["receivable"] += credit
        else:
            assets[pay]["posted"] -= debit
            assets[receive]["posted"] += credit
            paid += fee
        fees += fee

    for order in orders:
        parts = executions[order["id"]]
        ids = [p[0] for p in parts]
        _require(order["executions"] == ids and order["execution"] == (ids[0] if len(ids) == 1 else None)
                 and _atoms(order["filled"]) == sum(p[2] for p in parts)
                 and bool(ids) == (order["status"] in ("FILLED", "PARTIAL")))
        held = _atoms(order["reserved"])
        queued = order["status"] == "QUEUED"
        _require(held >= 0 and (held > 0) == queued and (not queued or order["arrival_ns"] > cut))
        assets[order["asset"]]["queued"] += held
        if parts:
            sequence = order["fee_order"]
            _require(sequence["order"] == order["intent"] and sequence["policy"]["asset"] == quote)
            facts = sequence["facts"]
            charges = _index([v for v in facts if v["kind"] == "report"], "prior")
            trades = _index([v for v in facts if v["kind"] == "fill"], "id")
            _require(trades.keys() == charges.keys() == set(ids))
            for key, pay, qty, principal, fee, traded in parts:
                _require(pay == order["asset"] and order["submitted_ns"] <= order["arrival_ns"] <= traded
                         and (_atoms(trades[key]["qty"]), _atoms(trades[key]["notional"])) == (qty, principal)
                         and _atoms(charges[key]["amount"]) == fee)

    _require(_atoms(book["fees_paid"]) == paid)
    balances = _index(book["assets"]["balances"], "asset")
    _require(balances.keys() <= assets.keys())
    for asset, row in assets.items():
        reserved = row["queued"] + row["payable"]
        free = row["posted"] - reserved
        units = row["posted"] - row["payable"] + row["receivable"]
        actual = balances.get(asset, {})
        _require(free >= 0 and _atoms(actual.get("free", "0")) == free
                 and _atoms(actual.get("reserved", "0")) == reserved)
        value = units if not units or asset == quote else None if rate is None else units * rate // _SCALE
        if units:
            line = lines.pop((owner, asset))
            _require(_atoms(line["economic"]) == units and
                     (line["value"] is None if value is None else _atoms(line["value"]) == value))
        row.update(free=free, reserved=reserved, economic=units, value=value)
    mark = assets[base]["value"]
    equity = None if mark is None else mark + assets[quote]["economic"]
    start = None if assets[base]["opening"] else assets[quote]["opening"]
    pnl = None if start is None or equity is None else equity - start
    return assets, dict(opening=start, equity=equity, pnl=pnl, fees=fees, posted_fees=paid)


def _security_book(book, fills, sales, cut, assets, result, base):
    from collections import deque
    lots = deque()
    realized = gross = unsettled = 0

    def reconcile():
        _require(_atoms(book["realized_pnl"]) == gross and len(book["lots"]) == len(lots))
        for row, lot in zip(book["lots"], lots):
            _require(row["asset"] == base and row["fill_ref"] == lot["fill_ref"]
                     and all(_atoms(row[k]) == lot[k] for k in ("qty", "cost", "entry_fee", "delivered")))

    posted = True
    # Native settlement uses value date and then original acceptance order.
    for fill in sorted(fills, key=lambda item: item["value_ns"]):
        key = fill["delivery"]
        qty, principal, fee = (_atoms(fill[k]) for k in ("qty", "principal", "fee"))
        if fill["value_ns"] > cut and posted:
            reconcile()
            posted = False
        if fill["side"] == "BUY":
            lots.append(dict(fill_ref=key, qty=qty, delivered=qty, cost=principal, entry_fee=fee))
        else:
            basis, entry_fee = _consume(lots, qty)
            gain = principal - fee - basis
            if posted:
                sale = sales.pop(key)
                _require((_atoms(sale["fee"]), _atoms(sale["cost_basis"]), _atoms(sale["realized_pnl"]),
                          _atoms(sale["realized_entry_fee"])) == (fee, basis, gain, entry_fee))
                gross += gain
                realized += gain - entry_fee
            else:
                unsettled += gain - entry_fee
    if posted:
        reconcile()
    _require(sum(lot["qty"] for lot in lots) == assets[base]["economic"])
    cost = sum(lot["cost"] + lot["entry_fee"] - lot["entry_fee"] *
               (lot["delivered"] - lot["qty"]) // lot["delivered"] for lot in lots)
    marked = assets[base]["value"]
    floating = None if marked is None else marked - cost
    _require(result["pnl"] is None or result["pnl"] == realized + unsettled + floating)
    result.update(realized=realized, pending_sale_pnl=unsettled, unrealized=floating, open_cost=cost)


def local_security_performance(*, data_root: Path, catalog_sha256: str, market_id: str,
                               operation: str, report: dict, clocks_ns=()) -> dict:
    """Reconcile one private security Replay report. Never publish the strategy rows in discovery."""
    return _covered_performance(data_root, catalog_sha256, market_id, operation, report, clocks_ns, "cash-security/1")


def local_fx_performance(*, data_root: Path, catalog_sha256: str, market_id: str,
                         operation: str, report: dict, clocks_ns=()) -> dict:
    """Reconcile both currency legs. Opening base currency has no inferred historical quote value."""
    return _covered_performance(data_root, catalog_sha256, market_id, operation, report, clocks_ns, "cash-fx/1")


def _covered_performance(data_root, catalog_sha256, market_id, operation, report, clocks_ns, model):
    data = _read(Path(data_root))
    if _digest(data) != catalog_sha256:
        raise MarketError(_STALE)
    try:
        _require(operation in ("BACKTEST", "PAPER"))
        _check_selection(data, (market_id, operation), (None, clocks_ns) if clocks_ns else None, report)
        entry, = (v for v in json.loads(data)["markets"] if v["id"] == market_id)
        terms = entry["reference"]["terms"]
        account = entry["simulation"]["account"]
        base, quote = terms["base"], terms["quote"]
        _require(terms["model"] == model and account["quote"] == quote)
        funding = _index(account["funds"], "asset")
        _require(funding and set(funding) <= ({base, quote} if model == "cash-fx/1" else {quote}))
        owners = {}
        for allocation in account["allocations"]:
            wallet = owners.setdefault(allocation["strategy"], {})
            asset = allocation["asset"]
            amount = _atoms(allocation["amount"])
            _require(asset in funding and asset not in wallet and amount > 0)
            wallet[asset] = amount
        ledger = report["ledger"]
        books = _index(ledger["strategies"], "strategy")
        _require(owners and owners.keys() == books.keys() and ledger["suspense"] == [])
        for asset, value in funding.items():
            _require(sum(w.get(asset, 0) for w in owners.values()) == _atoms(value["amount"]))
        for cash in _index(ledger["unallocated"], "asset").values():
            _require(cash["asset"] in funding and _atoms(cash["amount"]) == 0)
        orders = {owner: [] for owner in owners}
        for order in _index(report["orders"], "id").values():
            orders[order["strategy"]].append(order)
        sales, pending = _index(report["sales"], "id"), _index(report["pending"], "id")
        fills = {owner: [] for owner in owners}
        for fill in _index(report["fills"], "delivery").values():
            _require(fill["wallet"] == account["wallet"])
            fills[fill["strategy"]].append(fill)
        waiting = bool(pending) or any(o["status"] == "QUEUED" for o in report["orders"])
        _require(waiting == (report["status"] == "PENDING"))
        portfolio, cut = report["portfolio"], report["as_of_ns"]
        _require(portfolio["basis"] == "DISPLAYED_BID")
        lines = {(v["strategy"], v["asset"]): v for v in portfolio["lines"]}
        _require(len(lines) == len(portfolio["lines"]) and
                 portfolio["omitted"] == sum(v["value"] is None for v in lines.values()))
        rate = None
        if portfolio["marks"]:
            mark, = portfolio["marks"]
            rate = _atoms(mark["rate"])
            last = entry["reference"]["rows"][-1]
            _require(rate == _atoms(last["bids"][0]["price"])
                     and (mark["observed_ns"], mark["visible_ns"]) == (last["occurred_ns"], last["visible_ns"]))
            _require(rate > 0 and mark["base"] == base and mark["observed_ns"] <= mark["visible_ns"] <= cut
                     and cut - mark["observed_ns"] <= mark["max_age_ns"] == account["max_age_ns"])
        rows, native = {}, {}
        for owner, opening in owners.items():
            book = books[owner]["book"]
            assets, result = _cash_book(owner, opening, book, fills[owner], orders[owner], pending,
                                        lines, base, quote, cut, rate)
            if model == "cash-security/1":
                _security_book(book, fills[owner], sales, cut, assets, result, base)
            else:
                _require(book["lots"] == [] and _atoms(book["realized_pnl"]) == 0)
                native[owner] = {a: {k: _amount(v) for k, v in row.items()} for a, row in assets.items()}
            rows[owner] = result
        _require(not sales and not pending and not lines)
        totals = {}
        for field in next(iter(rows.values())):
            values = [v[field] for v in rows.values()]
            totals[field] = None if None in values else sum(values)
        _require(_amount(totals["equity"]) == portfolio["total"])

        def render(row):
            return {k: _amount(v) for k, v in row.items()}

        return dict(venue=terms["venue"], wallet=account["wallet"], listing=terms["listing"],
                    quote=quote, as_of_ns=cut, input=report["input"], omitted=portfolio["omitted"],
                    marks=deepcopy(portfolio["marks"]), total=render(totals),
                    strategies={owner: render(v) for owner, v in rows.items()},
                    **({"currencies": native} if native else {}))
    except MarketError:
        raise
    except (IndexError, KeyError, ValueError, TypeError, AttributeError, RecursionError, ArithmeticError):
        raise MarketError(_UNAVAILABLE) from None


def run_local_market(*, program_root: Path, data_root: Path, paper: bool,
                     expected_sha256: str, market_id: str, operation: str) -> dict:
    """Run the selected pinned observation or isolated, preconfigured native program."""
    if (expected_sha256 is None or not isinstance(market_id, str)
            or not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._:/-]{0,127}", market_id)
            or operation not in ("OBSERVE", "BACKTEST", "PAPER")):
        raise MarketError(_INVALID)
    return _call(program_root, data_root, paper, expected_sha256, (market_id, operation))
