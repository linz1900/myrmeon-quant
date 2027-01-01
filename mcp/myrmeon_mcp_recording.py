"""Research-only public recording controls and durable per-request receipts."""
from __future__ import annotations

from myrmeon_mcp_schema import SchemaViolation, validate

_ACTIONS = {"check_market_feed": "CHECK", "start_market_recording": "RECORD",
            "stop_market_recording": "STOP_RECORD"}
_MESSAGES = {
    "CHECK": "Check one installed public feed without starting a recording or attaching an observer.",
    "RECORD": "Start or locate a public recording. Reuse request_id only for retries. "
              "Read market_overview for current state and archive coverage.",
    "STOP_RECORD": "Stop only the reviewed public recording. Supply the exact stream and expected_capture_id "
                   "from market_overview. Use a new request_id for this stop. Observers stay attached.",
}


def _schema(action):
    fields = dict(
        source_id={"type": "string", "enum": [
            "adapter:binance-spot", "adapter:binance-usdm-perp", "adapter:polymarket",
            "reference:okx-spot", "reference:okx-swap", "reference:bybit-spot", "reference:bybit-linear"]},
        instrument={"type": "string", "pattern": "^[A-Za-z0-9.-]{2,67}$", "maxLength": 67},
        channels={"type": "array", "items": {"type": "string",
                  "enum": ["QUOTE", "TRADE", "DEPTH", "MARK", "INDEX", "FUNDING"]},
                  "minItems": 1, "maxItems": 6},
        depth={"type": "integer", "minimum": 1, "maximum": 20,
               "description": "Levels per side, up to the source max_depth in market_overview. "
                              "Default 1. Ignored without DEPTH."})
    if action != "CHECK":
        fields["request_id"] = {"type": "string", "pattern": "^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$",
                                "maxLength": 128}
    if action == "STOP_RECORD":
        fields["expected_capture_id"] = {"type": "string", "pattern": "^[a-f0-9]{32}$", "maxLength": 32}
    return {"type": "object", "properties": fields, "additionalProperties": False,
            "required": [k for k in fields if k != "depth"]}


TOOLS = [dict(name=name, description=_MESSAGES[action], inputSchema=_schema(action))
         for name, action in _ACTIONS.items()]
_SCHEMAS = {item["name"]: item["inputSchema"] for item in TOOLS}
_PUBLIC = frozenset({
    "CAPTURE_CHANGED", "GAMMA_BINDING_REQUIRED", "INSTRUMENT_INVALID", "PERMISSION_DENIED",
    "PUBLIC_CHECK_FAILED", "PUBLIC_CHECK_TIMEOUT", "PUBLIC_FEED_BUSY", "PUBLIC_FEED_NOT_RECEIVING",
    "PUBLIC_FEED_UNAVAILABLE", "PUBLIC_HOST_UNAVAILABLE", "PUBLIC_SOURCE_CHANGED", "PUBLIC_SOURCE_UNAVAILABLE",
})


class _Failure(ValueError):
    pass


def _allowed(server, name):
    try:
        return "research" in server.FACADE._authorize(name)["granted_scopes"]
    except Exception:
        return False


def _receipt(server, sdk, feeds, name, args, route):
    root = server.DATA_ROOT
    action = _ACTIONS[name]
    request = dict(route, action=action, consumer="desktop")
    if action == "STOP_RECORD":
        request["expected_capture_id"] = args["expected_capture_id"]

    def dispatch(guard):
        return sdk.market_subscription(program_root=server.ROOT, data_root=root, request=request,
                                       before_action=guard)

    if action == "CHECK":
        result = dispatch(lambda *_: _allowed(server, name))
        if result["phase"] != "CHECKED" or type(result["last_received_at_ns"]) is not int:
            raise _Failure("PUBLIC_CHECK_FAILED")
        return dict(route, status="CHECKED", last_received_at_ns=str(result["last_received_at_ns"]))

    # Only hashes of the trusted principal and opaque request key identify files.
    # A fresh request for the same stream still goes through the shared lane lock.
    identity = feeds._digest(["mcp-recording/1", server.PRINCIPAL, args["request_id"]])
    fingerprint = feeds._digest(request)
    base = root / "public-feeds"
    folder = base / "mcp-requests"
    for directory in (base, folder):
        directory.mkdir(exist_ok=True, parents=directory == base)
        feeds._plain(directory, True)
    path = folder / (identity + ".json")
    with feeds._lock(path.with_suffix(".lock"), 10) as acquired:
        if not acquired:
            raise _Failure("PUBLIC_FEED_BUSY")
        if not _allowed(server, name):
            raise _Failure("PERMISSION_DENIED")
        try:
            entry = feeds._read(path, 1024)
        except FileNotFoundError:
            entry = None
        else:
            if not isinstance(entry, dict):
                raise _Failure("RECORDING_UNCONFIRMED")
        replayed = entry is not None
        if replayed:
            if entry["request"] != fingerprint:
                raise _Failure("REQUEST_ID_CONFLICT")
            capture = entry["capture_id"]
            if (not feeds._CAPTURE.fullmatch(capture) or type(entry["existing"]) is not bool
                    or type(entry["confirmed"]) is not bool
                    or action == "STOP_RECORD" and capture != request["expected_capture_id"]):
                raise _Failure("RECORDING_UNCONFIRMED")
            if not entry["confirmed"]:
                # Crash between writing intent and acknowledgement. Never issue a
                # second start, or apply an old stop to a replacement recording.
                def matches(row):
                    return row["capture_id"] == capture and feeds._effective(feeds._route(row)) == route

                active = any(matches(r) and r["recording"] for r in feeds.snapshot(root))
                if not (action == "RECORD" and active) and not any(
                        matches(r) and not r["recording"] and r["integrity"] == "VERIFIED"
                        for r in feeds.captures(root)):
                    raise _Failure("RECORDING_UNCONFIRMED")
        else:
            def prepare(old, proposed):
                nonlocal entry
                if not _allowed(server, name):
                    return False
                entry = dict(request=fingerprint, capture_id=proposed or old["capture_id"],
                             existing=old["recording"], confirmed=False)
                feeds._save(path, entry)
                return True

            result = dispatch(prepare)
            if (not entry or entry["capture_id"] != result["capture_id"]
                    or result["recording"] != (action == "RECORD")):
                raise _Failure("RECORDING_UNCONFIRMED")
        if not entry["confirmed"]:
            feeds._save(path, dict(entry, confirmed=True))
        status = "STOPPED" if action == "STOP_RECORD" else "ALREADY_RECORDING" if entry["existing"] else "STARTED"
        return dict(route, status=status, capture_id=entry["capture_id"], request_id=args["request_id"],
                    replayed=replayed)


def call(server, name, args):
    """Return a bounded public receipt, never a raw Reader row or local diagnostic."""
    if type(name) is not str or name not in _SCHEMAS:
        raise ValueError("INVALID_ARGUMENTS")
    try:
        validate(_SCHEMAS[name], args)
    except SchemaViolation:
        raise ValueError("INVALID_ARGUMENTS") from None
    if not _allowed(server, name):
        raise ValueError("PERMISSION_DENIED")
    try:
        if not server.DATA_ROOT.is_absolute() or server.DATA_ROOT.resolve() != server.DATA_ROOT:
            raise _Failure("PUBLIC_FEED_UNAVAILABLE")
        sdk = server._market_sdk()
        with sdk._siblings("myrmeon_subscriptions") as modules:
            feeds = modules.myrmeon_subscriptions
            try:
                stream = {k: args[k] for k in ("source_id", "instrument", "channels")}
                route = feeds._route(feeds._effective(dict(stream, depth=args.get("depth", 1))))
                receipt = _receipt(server, sdk, feeds, name, args, route)
            except (sdk.MarketError, feeds.SubscriptionError) as exc:
                code = exc.code
                if code == "PARAMS_INVALID":
                    raise _Failure("INVALID_ARGUMENTS") from None
                raise _Failure(code if code in _PUBLIC else "PUBLIC_FEED_UNAVAILABLE") from None
        if not _allowed(server, name):
            raise _Failure("PERMISSION_DENIED")
        return receipt
    except _Failure as exc:
        raise ValueError(str(exc)) from None
    except Exception:
        raise ValueError("PUBLIC_FEED_UNAVAILABLE") from None
