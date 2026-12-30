"""Deterministic research projections of bounded, archive-inspected tables.

One mapping declares one instrument and source. Preserve row order and require
an explicit visibility clock or declared delay. The caller retains originals.
No network, executable adapter, market subscription or order routing lives here.
"""
from datetime import date
from decimal import Decimal
import re


_MAP = "local-market-map/1"
_ROW = "local-market-row/1"
_ID = ("provider", "source", "symbol", "venue", "listing")
_LEVEL = ("bid_price", "bid_size", "ask_price", "ask_size")
_SCALE = {"s": 1_000_000_000, "ms": 1_000_000, "us": 1_000, "ns": 1}
_LIMIT = (1 << 63) - 1
_CODE = "[A-Z][A-Z0-9]{0,15}"
_SIZE = ("SHARES", "BASE", "CONTRACTS")
_VOLUME = (*_SIZE, "QUOTE", "UNKNOWN")
_BOOK = ("BookDelta", "BookSnapshot")
_PERIOD = ("Bar", "FundingRate")
_COMMON = {"schema", "kind", *_ID, "time_unit", "units", "fields"}
_QUOTE_UNITS = {"price": "USD", "size": "SHARES"}
# Alternatives are exact field sets, apart from optional common identity checks.
_LAYOUTS = {
    "Bar": (("open", "close"), ("open", "close", "volume"), ("open", "high", "low", "close"),
            ("open", "high", "low", "close", "volume")),
    "Trade": (("trade_id", "price", "size", "side"),),
    "Quote": (_LEVEL,),
    "BookSnapshot": (("generation", "sequence"),),
    "BookDelta": (("generation", "sequence", "side", "price", "size"),),
    "FundingRate": (("rate",),),
    "CorporateAction": (("action", "amount"), ("action", "ratio")),
    "CustomObservation": (("name", "value"),),
}
_UNITS = {"Bar": dict(price="USD", volume="SHARES"), "FundingRate": dict(rate="FRACTION"),
          "CorporateAction": dict(amount="USD"), "CustomObservation": dict(value="SCORE")}
_ENUMS = {"Trade": {"side": ["BUY", "SELL", "UNKNOWN"]}, "BookDelta": {"side": ["BID", "ASK"]},
          "CorporateAction": {"action": ["DIVIDEND", "SPLIT"]}}


class MappingError(ValueError):
    """Fixed reasons that describe a mapping failure without echoing source values."""


def _require(ok, reason):
    if not ok:
        raise MappingError(reason)


def _kind(kind):
    _require(type(kind) is str and kind in _LAYOUTS, "Unsupported market kind")


def _example(kind):
    keys = _LAYOUTS[kind][1 if kind == "Bar" else 0]
    result = dict(schema=_MAP, kind=kind, provider="A", source="a", venue="us", listing="i17",
                  symbol="AAPL", time_unit="s", units=dict(_UNITS.get(kind, _QUOTE_UNITS)),
                  fields={k: "/" + k for k in ("event", "visible", *keys)})
    if kind == "Bar":
        result.update(period_ns=1_000_000_000, visible_delay_ns=0)
        result["fields"]["event"] = "/timestamp"
        del result["fields"]["visible"]
    if kind == "FundingRate":
        result.update(symbol="BTCUSD", venue="test-perp", listing="perp-1", period_ns=28_800_000_000_000)
    if kind == "BookSnapshot":
        result["levels"] = [{key: "/" + key for key in _LEVEL}]
    return result


def schema(kind: str | None = None) -> dict:
    """Machine-readable mapping contract. Every example is a complete mapping."""
    if kind is not None:
        _kind(kind)
    kinds = {}
    for name in _LAYOUTS if kind is None else (kind,):
        example = _example(name)
        units = {k: [v] if k == "rate" else _CODE for k, v in example["units"].items()}
        if "size" in units:
            units["size"] = list(_SIZE)
        if name == "Bar":
            units["volume"] = list(_VOLUME)
        if name == "CorporateAction":
            units["ratio"] = ["NEW_PER_OLD"]
        kinds[name] = dict(required_keys=sorted(example.keys() - {"visible_delay_ns"}),
                           field_sets=[list(keys) for keys in _LAYOUTS[name]],
                           enums={k: list(v) for k, v in _ENUMS.get(name, {}).items()},
                           units=units, example=example)
    return dict(schema="local-market-schema/1", mapping_schema=_MAP, row_schema=_ROW, kinds=kinds,
                time_units=[*_SCALE, "utc"], utc="YYYY-MM-DDTHH:MM:SS[.fffffffff]Z",
                clock="Map event and either visible or a nonnegative visible_delay_ns. Bar event is period end.",
                fields="Use distinct leaf JSON Pointers for the clock fields and one complete field set.",
                identity_checks=list(_ID), decimal_places=8, max_atoms=_LIMIT, min_atoms=-_LIMIT-1,
                max_time_ns=_LIMIT, time_fields={"event": "event_ns", "visible": "visible_ns"},
                volume_meaning=dict(SHARES="share count", BASE="base asset quantity", CONTRACTS="contract count",
                                    QUOTE="turnover in quote currency", UNKNOWN="retained without quantity semantics"),
                reserved_unit_codes_except_volume=["UNKNOWN"],
                book="Snapshot levels use 1..20 ordered paired maps. Delta size is absolute. Zero removes.",
                bar="Omit volume units for absent volume. Unspecified mapped volume units become UNKNOWN.",
                action_units={"DIVIDEND": {"amount": _CODE}, "SPLIT": {"ratio": "NEW_PER_OLD"}},
                quality=["PARTIAL_OHLC", "NO_VOLUME", "UNKNOWN_VOLUME_UNIT", "MODELED_VISIBILITY"])


def _text(value):
    _require(type(value) is str and value and value == value.strip() and value.isprintable()
             and len(value.encode("utf-8")) <= 128, "Invalid market identifier")
    return value


def _check_units(kind, mapped, units):
    _require(type(units) is dict, "Expected a units object")
    units = dict(units)
    keys = set(_UNITS.get(kind, _QUOTE_UNITS))
    if kind == "Bar":
        if "volume" in mapped:
            units.setdefault("volume", "UNKNOWN")
        else:
            keys.remove("volume")
    if kind == "CorporateAction" and "ratio" in mapped:
        keys = {"ratio"}
    _require(units.keys() == keys, "Incorrect unit fields")
    for key, unit in units.items():
        _require(type(unit) is str, "Expected unit code")
        if key == "volume":
            _require(unit in _VOLUME, "Invalid volume unit")
        elif key == "size":
            _require(unit in _SIZE, "Invalid size unit")
        elif key == "rate":
            _require(unit == "FRACTION", "Expected fractional funding rate")
        elif key == "ratio":
            _require(unit == "NEW_PER_OLD", "Expected new per old split ratio")
        else:
            _require(unit != "UNKNOWN" and re.fullmatch(_CODE, unit), "Invalid price or value unit")
    return units


def _pointer(path):
    _require(type(path) is str and path.startswith("/") and len(path) <= 4096
             and path.count("/") <= 64 and not re.search(r"~(?![01])", path)
             and not re.search(r"[\ud800-\udfff]", path), "Invalid leaf JSON pointer")
    return tuple(s.replace("~1", "/").replace("~0", "~") for s in path[1:].split("/"))


def verify_mapping(mapping: dict, fields: list[str]) -> dict:
    """Check a pure data mapping against the available leaf columns before reading values."""
    _require(type(mapping) is dict and mapping.get("schema") == _MAP, "Unsupported mapping version")
    kind = mapping.get("kind")
    _kind(kind)
    keys = _COMMON.copy()
    if kind == "BookSnapshot":
        keys.add("levels")
    if kind in _PERIOD:
        keys.add("period_ns")
        period = mapping.get("period_ns")
        _require(type(period) is int and 0 < period <= _LIMIT, "Invalid period in nanoseconds")
    columns = mapping.get("fields")
    _require(type(columns) is dict and "event" in columns, "Missing event field")
    delay = "visible_delay_ns" in mapping
    _require(("visible" in columns) != delay, "Provide exactly one visibility clock or delay")
    if delay:
        keys.add("visible_delay_ns")
        ns = mapping["visible_delay_ns"]
        _require(type(ns) is int and 0 <= ns <= _LIMIT, "Invalid visibility delay")
    _require(mapping.keys() == keys, "Missing or unexpected mapping key")
    for key in _ID:
        _text(mapping[key])
    _require(mapping["time_unit"] in (*_SCALE, "utc"), "Invalid timestamp unit")
    mapped = set(columns) - {"event", "visible", *_ID}
    _require(any(mapped == set(spec) for spec in _LAYOUTS[kind]), "Missing or unexpected data field")
    units = _check_units(kind, mapped, mapping["units"])
    _require(type(fields) is list and all(type(f) is str for f in fields) and len(fields) == len(set(fields)),
             "Invalid table columns")
    available = set(fields)
    targets = {}

    def add(key, pointer):
        _pointer(pointer)
        _require(pointer in available, "Missing mapped column")
        _require(pointer not in targets, "Duplicate mapped column")
        targets[pointer] = key

    for key, pointer in columns.items():
        add(key + "_ns" if key in ("event", "visible") else key, pointer)
    # A declared single-instrument table must still agree with canonical
    # identity columns, even when a mapping chooses another identifier.
    for pointer in fields:
        for key in _ID:
            if pointer.casefold() == "/" + key:
                _require(targets.get(pointer, key) == key, "Identity column repurposed")
                targets[pointer] = key
    if kind == "BookSnapshot":
        levels = mapping["levels"]
        _require(type(levels) is list and 1 <= len(levels) <= 20, "Invalid snapshot depth")
        for index, level in enumerate(levels):
            _require(type(level) is dict and set(level) == set(_LEVEL), "Incomplete snapshot level")
            for key in _LEVEL:
                add(f"levels/{index}/{key}", level[key])
    return dict(kind=kind, mapping_schema=_MAP, row_schema=_ROW, units=units, targets=targets,
                unknown_units=["volume"] if units.get("volume") == "UNKNOWN" else [])


def _get(row, tokens):
    value = row
    for key in tokens:
        if type(value) is dict and key in value:
            value = value[key]
        elif type(value) is list and re.fullmatch(r"0|[1-9][0-9]{0,8}", key) and int(key) < len(value):
            value = value[int(key)]
        else:
            raise MappingError("Missing mapped value")
    _require(type(value) in (int, str, Decimal) and value != "", "Expected nonempty scalar")
    return value


def _integer(value):
    if type(value) is str and re.fullmatch("0|[1-9][0-9]{0,18}", value):
        value = int(value)
    _require(type(value) is int and 0 <= value <= _LIMIT, "Invalid nonnegative integer")
    return value


def _time(value, unit):
    if unit == "utc":
        match = type(value) is str and re.fullmatch(
            r"([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2}):([0-9]{2})(?:\.([0-9]{1,9}))?Z", value)
        _require(match, "Expected UTC timestamp with Z suffix")
        year, month, day, hour, minute, second = map(int, match.groups()[:6])
        _require(hour < 24 and minute < 60 and second < 60, "Invalid UTC clock")
        try:
            days = (date(year, month, day) - date(1970, 1, 1)).days
        except ValueError:
            raise MappingError("Invalid UTC date") from None
        ns = ((days * 24 + hour) * 3600 + minute * 60 + second) * _SCALE["s"]
        ns += int((match[7] or "").ljust(9, "0"))
    else:
        ns = _integer(value) * _SCALE[unit]
    return _integer(ns)


def _number(value, *, signed=False, zero=False):
    # Validate length and exponent before rendering a Decimal in fixed notation.
    if type(value) is Decimal:
        _require(value.is_finite() and -64 <= value.as_tuple().exponent <= 64
                 and len(value.as_tuple().digits) <= 64, "Invalid decimal precision")
        text = format(value, "f")
    else:
        _require(type(value) is str or type(value) is int and -_LIMIT <= value <= _LIMIT,
                 "Invalid decimal type")
        text = str(value)
    _require(len(text) <= 64 and re.fullmatch(r"-?[0-9]+(?:\.[0-9]+)?", text), "Invalid decimal")
    whole, _, frac = text.lstrip("-").partition(".")
    whole, frac = whole.lstrip("0") or "0", frac.rstrip("0")
    _require(len(frac) <= 8, "Decimal exceeds eight places")
    atoms = int(whole + frac.ljust(8, "0"))
    negative = text.startswith("-") and atoms != 0
    _require(atoms <= _LIMIT + int(negative), "Decimal overflow")
    _require(signed or not negative and (atoms or zero), "Invalid amount sign")
    return ("-" if negative else "") + whole + ("." + frac if frac else "")


def _level(values):
    level = {key: _number(values[key]) for key in _LEVEL}
    _require(Decimal(level["bid_price"]) < Decimal(level["ask_price"]), "Locked or crossed quote")
    return level


def _payload(kind, data, row):
    if kind == "Bar":
        for key in ("open", "high", "low", "close", "volume"):
            if key in data:
                row[key] = _number(data[key], zero=key == "volume")
        if "high" in data:
            _require(all(Decimal(row["low"]) <= Decimal(row[k]) <= Decimal(row["high"])
                         for k in ("open", "close")), "Invalid bar range")
        else:
            row["quality"].append("PARTIAL_OHLC")
        if "volume" not in data:
            row["quality"].append("NO_VOLUME")
        elif row["units"]["volume"] == "UNKNOWN":
            row["quality"].append("UNKNOWN_VOLUME_UNIT")
    elif kind == "Quote":
        row.update(_level(data))
    elif kind in ("Trade", "BookDelta"):
        _require(data["side"] in _ENUMS[kind]["side"], "Invalid side")
        row.update(price=_number(data["price"]), size=_number(data["size"], zero=kind == "BookDelta"),
                   side=data["side"])
        if kind == "Trade":
            trade = data["trade_id"]
            row["trade_id"] = str(_integer(trade)) if type(trade) is int else _text(trade)
    elif kind == "FundingRate":
        row["rate"] = _number(data["rate"], signed=True)
    elif kind == "CorporateAction":
        key, action = ("amount", "DIVIDEND") if "amount" in data else ("ratio", "SPLIT")
        _require(data["action"] == action, "Corporate action and units disagree")
        row.update(action=action)
        row[key] = _number(data[key])
    elif kind == "CustomObservation":
        row.update(name=_text(data["name"]), value=_number(data["value"], signed=True))
    if kind in _BOOK:
        for key in ("generation", "sequence"):
            row[key] = _integer(data[key])
            _require(row[key] > 0, "Invalid book generation or sequence")


def _order(kind, prior, row):
    gap = row["event_ns"] - prior["event_ns"]
    _require(row["visible_ns"] >= prior["visible_ns"] and gap >= 0, "Market clocks moved backwards")
    if kind not in (*_BOOK, "Trade"):
        _require(gap > 0, "Duplicate event timestamp")
    if kind == "Bar":
        _require(gap >= row["period_ns"], "Overlapping bars")
    if kind == "CustomObservation":
        _require(row["name"] == prior["name"], "Mixed observation names")
    if kind in _BOOK:
        advance = row["sequence"] - prior["sequence"]
        _require(row["generation"] == prior["generation"] and advance > 0, "Invalid book continuity")
        _require(kind != "BookDelta" or advance == 1, "Missing book delta")


def project(mapping: dict, table: dict) -> dict:
    """Project all rows or refuse the table. Never sort, repair or infer missing economics."""
    _require(type(table) is dict and type(table.get("rows")) is list and table["rows"], "Expected data rows")
    checked = verify_mapping(mapping, table.get("fields"))
    kind = checked["kind"]
    identity = {key: mapping[key] for key in _ID}
    columns = {k: _pointer(p) for k, p in mapping["fields"].items()}
    levels = [{k: _pointer(p) for k, p in level.items()} for level in mapping.get("levels", [])]
    rows, trades = [], set()
    checks = [(_pointer(pointer), key) for pointer, key in checked["targets"].items() if key in _ID]
    for record in table["rows"]:
        data = {key: _get(record, path) for key, path in columns.items()}
        _require(all(_get(record, path) == identity[key] for path, key in checks), "Mapped identity mismatch")
        event = _time(data["event"], mapping["time_unit"])
        modeled = "visible_delay_ns" in mapping
        visible = (_integer(event + mapping["visible_delay_ns"]) if modeled
                   else _time(data["visible"], mapping["time_unit"]))
        _require(visible >= event, "Visibility precedes event")
        row = dict(schema=_ROW, kind=kind, **identity, event_ns=event, visible_ns=visible,
                   quality=[], units=checked["units"].copy())
        if kind in _PERIOD:
            row["period_ns"] = mapping["period_ns"]
        _payload(kind, data, row)
        if levels:
            row["levels"] = [_level({k: _get(record, path) for k, path in level.items()}) for level in levels]
            for a, b in zip(row["levels"], row["levels"][1:]):
                _require(Decimal(a["bid_price"]) > Decimal(b["bid_price"])
                         and Decimal(a["ask_price"]) < Decimal(b["ask_price"]), "Unordered book levels")
        if kind == "Trade":
            _require(row["trade_id"] not in trades, "Duplicate trade identifier")
            trades.add(row["trade_id"])
        if modeled:
            row["quality"].append("MODELED_VISIBILITY")
        if rows:
            _order(kind, rows[-1], row)
        rows.append(row)
    return dict(rows=rows, targets=checked["targets"], unknown_units=checked["unknown_units"])
