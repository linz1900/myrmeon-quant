"""Offline unit tests for the local MQP1 quote tape codec. No native process required."""
from copy import deepcopy
from hashlib import sha256
import json
from pathlib import Path
import struct
import sys
import unittest
from unittest.mock import patch
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parent / "research"))
import myrmeon_quote_packets as packets

ROUTE = dict(source="quotes", venue="offline", listing="L-17")
HEADER = struct.Struct(">4sBHH32s")
FRAME = struct.Struct(">HHII")


def row(n, spot=False):
    t = 1_770_000_000_000_000_000 + n
    book = dict(occurrence=f"book-{n}", alias="quotes", venue="offline",
                bids=[dict(price="1.01", qty="2")], asks=[dict(price="1.03", qty="3")])
    if spot:
        return dict(book, schema="local-depth/1", product="SPOT", native="A-B",
                    source_sequence=n, source_generation=7, occurred_at_ns=t, received_at_ns=t,
                    available_at_ns=t + 1)
    return dict(book, listing="L-17", sequence=n, generation=7,
                occurred_ns=t, received_ns=t, visible_ns=t + 1)


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


def sealed(data):
    return data + sha256(data).digest()


def fixture(bodies, *, magic=b"MQP1", codec=0, frames=None, total=None, indexed=None,
            count=1, declared=None, transform=None):
    """Form independent, checksummed frames even for deliberately malformed inputs."""
    route = sha256(b'["quotes","offline","L-17"]').digest()
    head = HEADER.pack(magic, codec, len(bodies) if frames is None else frames,
                       len(bodies) if total is None else total, route)
    data = head
    for i, body in enumerate(bodies, 1):
        wire = zlib.compress(body) if codec else body
        if transform:
            wire = transform(wire)
        meta = FRAME.pack(indexed[i - 1] if indexed else i, count, len(wire),
                          len(body) if declared is None else declared)
        data += meta + sha256(head + meta + wire).digest() + wire
    return sealed(data)


class QuotePackets(unittest.TestCase):
    def test_independent_wire_and_roundtrip(self):
        for spot in (True, False):
            rows = [row(n, spot) for n in range(1, 6)]
            saved = deepcopy(rows)
            for compressed in (False, True):
                wire = fixture([canonical([r]) for r in rows], codec=int(compressed))
                self.assertEqual(packets.decode_packets(wire, **ROUTE), rows)
                for size in (1, 2, 128):
                    data = packets.encode_packets(rows, **ROUTE, compressed=compressed, batch_size=size)
                    self.assertEqual(packets.decode_packets(data, **ROUTE), saved)
                    self.assertEqual(HEADER.unpack_from(data)[2], (len(rows) + size - 1) // size)
            self.assertEqual(saved, rows)

    def test_identity_and_encode_bounds(self):
        data = packets.encode_packets([row(1, True)], compressed=False, **ROUTE)
        for key in ROUTE:
            with self.assertRaises(ValueError):
                packets.decode_packets(data, **dict(ROUTE, **{key: "other"}))
        for rows, compressed, size in (([], False, 1), ([row(1)] * 4097, True, 1),
                                       ([row(1)], False, 0), ([row(1)], False, 129),
                                       ([row(1)], True, True), ([row(1)], 1, 2)):
            with self.assertRaises(ValueError):
                packets.encode_packets(rows, **ROUTE, compressed=compressed, batch_size=size)

    def test_cross_frame_rows(self):
        for spot in (False, True):
            start, next_row = row(1, spot), row(2, spot)
            seq, generation, visible = (("source_sequence", "source_generation", "available_at_ns")
                                        if spot else ("sequence", "generation", "visible_ns"))
            for key, value in (("alias", "other"), ("venue", "other"),
                               ("native" if spot else "listing", "other"),
                               (generation, 8), (generation, False), (seq, 1), (seq, 3),
                               ("occurrence", start["occurrence"]), (visible, 0),
                               ("extra", "ignored"), ("bids", []), ("asks", next_row["bids"]),
                               ("asks", [dict(qty="0", price="2")]),
                               ("bids", [dict(qty="1", price="1e3")]),
                               ("asks", [dict(qty="1", price="2")] * 21)):
                rows = [start, dict(next_row, **{key: value})]
                with self.subTest(spot=spot, key=key, value=value):
                    with self.assertRaises(ValueError):
                        packets.encode_packets(rows, **ROUTE, compressed=True)
                    with self.assertRaises(ValueError):
                        packets.decode_packets(fixture([canonical([r]) for r in rows]), **ROUTE)
        for rows in ([row(1), row(2, True)], [row(2)], [dict(row(1), sequence=True)]):
            with self.assertRaises(ValueError):
                packets.decode_packets(fixture([canonical([r]) for r in rows]), **ROUTE)

    def test_truncated_reordered_or_corrupt_frames(self):
        bodies = [canonical([row(i)]) for i in range(1, 4)]
        valid = fixture(bodies, codec=1)
        for i in range(len(valid)):
            with self.assertRaises(ValueError):
                packets.decode_packets(valid[:i], **ROUTE)
        broken = bytearray(valid[:-32])
        broken[-1] ^= 1
        for data in (sealed(bytes(broken)), valid + b"!", sealed(valid[:-32] + b"!"),
                     fixture(bodies, magic=b"MQP2"), fixture(bodies, codec=2),
                     fixture(bodies[:2], frames=3, total=3), fixture(bodies, total=4),
                     fixture(bodies, frames=2), fixture(bodies, indexed=[1, 3, 2]),
                     fixture(bodies, indexed=[1, 2, 2]), fixture(bodies, declared=1),
                     fixture(bodies, total=4097), fixture(bodies, count=2, total=6)):
            with self.assertRaises(ValueError):
                packets.decode_packets(data, **ROUTE)

    def test_strict_json_even_with_valid_checksums(self):
        body = canonical([row(2)])
        for invalid in (body + b"\n", b"\xff", b"[[", b"[" * 2000 + b"]" * 2000,
                        body.replace(b'"qty":', b'"qty":"2","qty":', 1),
                        body.replace(b'"sequence":2', b'"sequence":2,"sequence":2'),
                        body.replace(b'"sequence":2', b'"sequence":2.0'),
                        body.replace(b'"sequence":2', b'"sequence":NaN')):
            with self.assertRaises(ValueError):
                packets.decode_packets(fixture([canonical([row(1)]), invalid], codec=1), **ROUTE)

    def test_no_codec_fallback_or_excess_expansion(self):
        body = canonical([row(1)])
        for transform in (lambda w: w[:-1], lambda w: w + b"!", lambda w: w + zlib.compress(b""),
                          lambda w: body, lambda w: zlib.compress(b"x" * (1 << 20))):
            with self.assertRaises(ValueError):
                packets.decode_packets(fixture([body], codec=1, transform=transform), **ROUTE)
        with self.assertRaises(ValueError):
            packets.decode_packets(fixture([zlib.compress(body)]), **ROUTE)
        rows = [row(1), row(2)]
        valid = packets.encode_packets(rows, **ROUTE, compressed=True, batch_size=1)
        for limit, bound in (("_PLAIN_BYTES", len(body)), ("_FRAME_BYTES", len(body) - 1),
                             ("_WIRE_BYTES", len(valid) - 1)):
            with patch.object(packets, limit, bound):
                with self.assertRaises(ValueError):
                    packets.decode_packets(valid, **ROUTE)
                with self.assertRaises(ValueError):
                    packets.encode_packets(rows, **ROUTE, compressed=True, batch_size=1)


if __name__ == "__main__":
    unittest.main()
