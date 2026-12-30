"""Offline quote imports. Retain before parsing and project complete snapshots only."""

import argparse
from decimal import Decimal
import json
from pathlib import Path
import re

if __package__:
    from .myrmeon_data_catalog import register_receipt
    from .myrmeon_source_archive import archive_bytes, inspect_table, read_bytes
    from .myrmeon_quote_packets import encode_packets
else:
    from myrmeon_data_catalog import register_receipt
    from myrmeon_source_archive import archive_bytes, inspect_table, read_bytes
    from myrmeon_quote_packets import encode_packets

_KEYS = {"schema", "format", "kind", "model", "provider", "source", "venue", "listing",
         "symbol", "native", "time_unit", "price_scale", "size_scale", "fields", "levels"}
_FIELDS = {"symbol", "venue", "generation", "sequence", "occurrence", "event", "received", "visible"}
_LEVEL = {"bid_price", "bid_size", "ask_price", "ask_size"}
_TIME = {"s": 1_000_000_000, "ms": 1_000_000, "us": 1_000, "ns": 1}
_CASH = "cash-spot/1"


class ImportRejected(ValueError):
    """The caller can always identify the two retained inputs of a rejected conversion."""

    def __init__(self, raw_id, rule_id, receipt_id):
        self.raw_sha256 = raw_id
        self.mapping_sha256 = rule_id
        self.receipt_sha256 = receipt_id
        super().__init__(f"Local quote import rejected. Retained receipt {receipt_id}")


def canonical(data):
    return json.dumps(data, sort_keys=True, ensure_ascii=False, separators=(",", ":"),
                      allow_nan=False).encode("utf-8")


def _require(ok):
    if not ok:
        raise ValueError("Invalid local quote mapping or source value")


def _unique(pairs):
    out = {}
    for key, value in pairs:
        _require(key not in out)
        out[key] = value
    return out


def _compile(mapping: bytes):
    _require(0 < len(mapping) <= 65536)
    spec = json.loads(mapping.decode("utf-8-sig"), object_pairs_hook=_unique)
    _require(type(spec) is dict and spec.keys() == _KEYS
             and spec["schema"] == "local-quote-map/1" and spec["kind"] == "BOOK_SNAPSHOT"
             and spec["model"] in (_CASH, "cash-security/1", "cash-fx/1")
             and spec["format"] in ("csv", "jsonl") and spec["time_unit"] in _TIME)
    for k in ("source", "listing", "venue"):
        _require(type(spec[k]) is str and re.fullmatch(r"[a-zA-Z0-9._:/-]{1,128}", spec[k]))
    for k in ("provider", "symbol"):
        _require(type(spec[k]) is str and spec[k].strip() == spec[k] and 0 < len(spec[k].encode()) <= 128)
    if spec["model"] == _CASH:
        _require(type(spec["native"]) is str and re.fullmatch(r"[a-zA-Z0-9._:/-]{1,128}", spec["native"]))
    else:
        _require(spec["native"] is None)
    for k in ("price_scale", "size_scale"):
        _require(type(spec[k]) is int and 0 <= spec[k] <= 12)
    fields, levels = spec["fields"], spec["levels"]
    _require(type(fields) is dict and fields.keys() == _FIELDS
             and type(levels) is list and 1 <= len(levels) <= (20 if spec["model"] == _CASH else 8))
    pointers = list(fields.values())
    for level in levels:
        _require(type(level) is dict and level.keys() == _LEVEL)
        pointers.extend(level.values())
    paths = {}
    for ptr in pointers:
        _require(type(ptr) is str and ptr.startswith("/") and ptr not in paths and not re.search(r"~(?![01])", ptr))
        paths[ptr] = tuple(t.replace("~1", "/").replace("~0", "~") for t in ptr.split("/")[1:])
    return spec, paths


def _lookup(row, tokens):
    item = row
    for token in tokens:
        if isinstance(item, list):
            _require(re.fullmatch(r"0|[1-9][0-9]{0,8}", token))
            item = item[int(token)]
        else:
            _require(type(item) is dict)
            item = item[token]
    _require(type(item) in (str, int, Decimal))
    return item


def _integer(value):
    text = str(value)
    _require(re.fullmatch(r"0|[1-9][0-9]{0,18}", text))
    return int(text)


def _amount(value, scale):
    # Shift the decimal point without invoking a rounding context.
    text = str(value)
    _require(len(text) <= 64 and re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", text))
    whole, _, frac = text.partition(".")
    digits = whole.zfill(scale + 1)
    if scale:
        digits, frac = digits[:-scale], digits[-scale:] + frac
    frac = frac.rstrip("0")
    _require(len(frac) <= 8)
    return (digits.lstrip("0") or "0") + ("." + frac if frac else "")


def _project(row, spec, paths):
    get = lambda ref: _lookup(row, paths[ref])
    f = {k: get(ptr) for k, ptr in spec["fields"].items()}
    _require(str(f["symbol"]) == spec["symbol"] and f["venue"] == spec["venue"])
    for field, value in row.items():
        key = field.casefold()
        if key in ("symbol", "venue", "listing", "source", "provider"):
            _require(str(value) == spec[key])
    event, received, visible = (_integer(f[k]) * _TIME[spec["time_unit"]] for k in ("event", "received", "visible"))
    generation, sequence = _integer(f["generation"]), _integer(f["sequence"])
    quote = dict(venue=spec["venue"], alias=spec["source"], occurrence=str(f["occurrence"]))
    for side in ("bid", "ask"):
        quote[side + "s"] = [
            dict(price=_amount(get(level[side + "_price"]), spec["price_scale"]),
                 qty=_amount(get(level[side + "_size"]), spec["size_scale"])) for level in spec["levels"]]
    if spec["model"] == _CASH:
        quote.update(schema="local-depth/1", product="SPOT", native=spec["native"],
                     source_generation=generation, source_sequence=sequence,
                     occurred_at_ns=event, received_at_ns=received, available_at_ns=visible)
    else:
        quote.update(listing=spec["listing"], generation=generation, sequence=sequence,
                     occurred_ns=event, received_ns=received, visible_ns=visible)
    return quote


def import_quotes(root: Path, raw: bytes, mapping: bytes) -> dict:
    """Return normalized rows and a durable receipt. No source or mapping is executed."""
    raw_id = archive_bytes(root, raw)
    rule_id = archive_bytes(root, mapping)
    receipt = dict(schema="local-quote-import/1", raw_sha256=raw_id, mapping_sha256=rule_id)
    try:
        spec, paths = _compile(mapping)
        route = {key: spec[key] for key in ("source", "venue", "listing")}
        receipt.update(format=spec["format"], provider=spec["provider"], symbol=spec["symbol"],
                       native=spec["native"], route=route, model=spec["model"])
        table = inspect_table(raw, format=spec["format"])
        targets = {p: k for k, p in spec["fields"].items()}
        for i, level in enumerate(spec["levels"], 1):
            targets.update({p: f"{k}[{i}]" for k, p in level.items()})
        receipt.update(count=len(table["rows"]), targets=targets)
        fields = set(table["fields"])
        used = set(paths)
        receipt.update(fields=sorted(fields), counts=table["counts"], mapped=sorted(fields & used),
                       retained_only=sorted(fields - used), missing=sorted(used - fields))
        _require(used <= fields)
        rows = [_project(row, spec, paths) for row in table["rows"]]
        # Apply the same snapshot, ordering and precision checks as packet input.
        encode_packets(rows, **route, compressed=False)
    except (ValueError, KeyError, IndexError, TypeError, OverflowError, RecursionError, ArithmeticError) as error:
        receipt["status"] = "REJECTED"
        receipt_id = register_receipt(root, receipt)
        raise ImportRejected(raw_id, rule_id, receipt_id) from error
    time_key = "occurred_at_ns" if spec["model"] == _CASH else "occurred_ns"
    receipt.update(status="NORMALIZED", first_ns=str(rows[0][time_key]), last_ns=str(rows[-1][time_key]),
                   rows_sha256=archive_bytes(root, canonical(rows)))
    receipt_id = register_receipt(root, receipt)
    return dict(rows=rows, receipt=receipt, receipt_sha256=receipt_id)


def restore_table(root: Path, receipt_sha256: str) -> dict:
    """Reconstruct all input columns, including fields unused by the current mapping."""
    receipt = json.loads(read_bytes(root, receipt_sha256))
    _require(receipt.get("schema") == "local-quote-import/1")
    spec = _compile(read_bytes(root, receipt["mapping_sha256"]))[0]
    return inspect_table(read_bytes(root, receipt["raw_sha256"]), format=spec["format"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("mapping", type=Path)
    parser.add_argument("archive", type=Path)
    args = parser.parse_args()
    raw = args.source.read_bytes()
    archive_bytes(args.archive, raw)
    try:
        result = import_quotes(args.archive, raw, args.mapping.read_bytes())
    except ImportRejected as problem:
        parser.exit(1, str(problem) + "\n")
    print(json.dumps({k: v for k, v in result.items() if k != "rows"}, sort_keys=True))
