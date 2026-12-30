"""MQP1, a bounded offline packet format for synthetic quote fixtures.

Network byte order. The header identifies the codec, frame count, row count
and SHA-256 of the canonical [source, venue, listing] array. Each frame has
a one-based index, row count, wire and plain lengths, a SHA-256 checksum of
header + frame metadata + wire bytes, and one canonical UTF-8 JSON array,
optionally compressed as an independent zlib stream. The final SHA-256 covers
all preceding bytes. Checksums detect damage, they do not authenticate a sender.

A tape begins at sequence one and has one generation and one row format.
Spot rows carry a native symbol. Replay still resolves that symbol against
the listing and checks market rules, source rights, calendars and freshness.
"""
import hashlib
import json
import re
import struct
import zlib

_HEADER = struct.Struct(">4sBHH32s")
_FRAME = struct.Struct(">HHII")
_SUM = 32
_FRAME_BYTES = 256 << 10
_WIRE_BYTES = 4 << 20
_PLAIN_BYTES = 4 << 20
_BATCH = 128
_ROWS = 4096
_ID = re.compile(r"[A-Za-z0-9._:/-]{1,128}")
_AMOUNT = re.compile(r"(?:0|[1-9][0-9]{0,11})(?:\.[0-9]{0,7}[1-9])?")
_COMMON = {"venue", "alias", "occurrence", "bids", "asks"}
_SPOT_TIMES = ("occurred_at_ns", "received_at_ns", "available_at_ns")
_DATED_TIMES = ("occurred_ns", "received_ns", "visible_ns")
_SPOT = _COMMON | {"schema", "product", "native", "source_generation", "source_sequence", *_SPOT_TIMES}
_DATED = _COMMON | {"listing", "generation", "sequence", *_DATED_TIMES}


def _require(ok):
    if not ok:
        raise ValueError("invalid MQP1 quote packet")


def _digest(data):
    return hashlib.sha256(data).digest()


def _canonical(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()


def _route(source, venue, listing):
    for value in (source, venue, listing):
        _require(type(value) is str and _ID.fullmatch(value))
    return _digest(_canonical([source, venue, listing]))


def _amount(value, bits):
    _require(type(value) is str and _AMOUNT.fullmatch(value))
    whole, _, fraction = value.partition(".")
    raw = int(whole + fraction.ljust(8, "0"))
    _require(0 < raw < 1 << bits)
    return raw


def _best(levels, bids):
    _require(type(levels) is list and 1 <= len(levels) <= 20)
    prices = []
    for level in levels:
        _require(type(level) is dict and level.keys() == {"price", "qty"})
        price = _amount(level["price"], 63)
        _amount(level["qty"], 64)
        if prices:
            _require(price < prices[-1] if bids else price > prices[-1])
        prices.append(price)
    return prices[0]


def _validate(rows, source, venue, listing):
    seen = set()
    identity = previous = None
    for index, row in enumerate(rows, 1):
        _require(type(row) is dict)
        spot = row.keys() == _SPOT
        _require(spot or row.keys() == _DATED)
        _require(row["alias"] == source and row["venue"] == venue)
        occurrence = row["occurrence"]
        _require(type(occurrence) is str and _ID.fullmatch(occurrence) and occurrence not in seen)
        seen.add(occurrence)
        if spot:
            _require(row["schema"] == "local-depth/1" and row["product"] == "SPOT")
            _require(type(row["native"]) is str and _ID.fullmatch(row["native"]))
            generation, seq = row["source_generation"], row["source_sequence"]
        else:
            _require(row["listing"] == listing)
            generation, seq = row["generation"], row["sequence"]
        _require(type(generation) is int and 0 < generation < 1 << 63)
        _require(type(seq) is int and seq == index)
        current = (generation, row.get("native"))
        _require(identity is None or identity == current)
        identity = current
        times = tuple(row[k] for k in (_SPOT_TIMES if spot else _DATED_TIMES))
        _require(all(type(t) is int and 0 <= t < 1 << 63 for t in times))
        _require(times[0] <= times[1] <= times[2])
        _require(previous is None or all(a <= b for a, b in zip(previous, times)))
        previous = times
        _require(_best(row["bids"], True) < _best(row["asks"], False))


def encode_packets(rows, *, source: str, venue: str, listing: str, compressed: bool, batch_size: int = 2) -> bytes:
    """Encode one complete local tape. Each frame has its own compression boundary."""
    route = _route(source, venue, listing)
    _require(type(compressed) is bool and type(batch_size) is int and 1 <= batch_size <= _BATCH)
    _require(type(rows) in (list, tuple) and 1 <= len(rows) <= _ROWS)
    _validate(rows, source, venue, listing)
    starts = range(0, len(rows), batch_size)
    header = _HEADER.pack(b"MQP1", int(compressed), len(starts), len(rows), route)
    packet = bytearray(header)
    expanded = 0
    for index, start in enumerate(starts, 1):
        batch = rows[start:start + batch_size]
        plain = _canonical(batch)
        expanded += len(plain)
        _require(len(plain) <= _FRAME_BYTES and expanded <= _PLAIN_BYTES)
        wire = zlib.compress(plain) if compressed else plain
        _require(len(wire) <= _FRAME_BYTES)
        meta = _FRAME.pack(index, len(batch), len(wire), len(plain))
        _require(len(packet) + len(meta) + 2 * _SUM + len(wire) <= _WIRE_BYTES)
        packet.extend(meta + _digest(header + meta + wire) + wire)
    packet.extend(_digest(packet))
    return bytes(packet)


def _unique(pairs):
    result = {}
    for key, value in pairs:
        _require(key not in result)
        result[key] = value
    return result


def _reject_number(_):
    raise ValueError("invalid MQP1 number")


def _batch(wire, compressed, size, count):
    try:
        if compressed:
            decoder = zlib.decompressobj()
            plain = decoder.decompress(wire, size + 1)
            _require(decoder.eof and not decoder.unconsumed_tail and not decoder.unused_data)
        else:
            plain = wire
        _require(len(plain) == size)
        rows = json.loads(plain.decode("utf-8"), object_pairs_hook=_unique,
                          parse_float=_reject_number, parse_constant=_reject_number)
        _require(type(rows) is list and len(rows) == count and _canonical(rows) == plain)
        return rows
    except (zlib.error, ValueError, RecursionError):
        raise ValueError("invalid MQP1 frame") from None


def decode_packets(data: bytes, *, source: str, venue: str, listing: str) -> list[dict]:
    """Return rows only after the entire tape, including cross-frame history, verifies."""
    _require(type(data) is bytes and _HEADER.size + _SUM <= len(data) <= _WIRE_BYTES)
    end = len(data) - _SUM
    _require(_digest(memoryview(data)[:end]) == data[end:])
    header = data[:_HEADER.size]
    magic, codec, frames, total, route = _HEADER.unpack(header)
    _require(magic == b"MQP1" and codec in (0, 1) and route == _route(source, venue, listing))
    _require(1 <= frames <= total <= min(_ROWS, frames * _BATCH))
    pos = len(header)
    expanded = 0
    rows = []
    for index in range(1, frames + 1):
        _require(pos + _FRAME.size + _SUM <= end)
        meta = data[pos:pos + _FRAME.size]
        pos += len(meta)
        ordinal, count, length, size = _FRAME.unpack(meta)
        expanded += size
        _require(ordinal == index and 1 <= count <= _BATCH and len(rows) + count <= total)
        _require(1 <= size <= _FRAME_BYTES and expanded <= _PLAIN_BYTES)
        _require(1 <= length <= _FRAME_BYTES and pos + _SUM + length <= end)
        checksum = data[pos:pos + _SUM]
        pos += _SUM
        wire = data[pos:pos + length]
        pos += length
        _require(checksum == _digest(header + meta + wire))
        rows.extend(_batch(wire, codec, size, count))
    _require(pos == end and len(rows) == total)
    _validate(rows, source, venue, listing)
    return rows
