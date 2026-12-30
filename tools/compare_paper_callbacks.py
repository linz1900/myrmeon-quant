"""Compare independently verified interleaved PAPER controls.

Use after each within-program uninterrupted versus restart check. These files
summarize those runs and do not certify a process, journal, permission or lease.
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path

from paper_interleaved_reference import reference_schema
from paper_pause_witness import _canonical
from paper_paused_fills import interleaved_callback


def _read(path, builtin, idle_first, first_fee):
    with path.open("rb") as source:
        raw = source.read(65537)
    assert len(raw) <= 65536
    value = json.loads(raw)
    assert _canonical(value) + b"\n" == raw
    fields = {"schema", "manifest", "program", "callback", "orders", "visible", "domain", "signals", "account"}
    if builtin:
        fields.update(("snapshot", "opening"))
    assert set(value) == fields and value["schema"] == reference_schema(builtin, idle_first, first_fee)
    if first_fee:
        effects = value["domain"]
        pending = effects[3]
        assert pending["trade"] == "binance-spott3" and pending["kind"] == "FILL_APPLIED"
        assert pending["settlement"]["fee"] == "0" and pending["settlement"]["fee_status"] == "PENDING_QUOTE_V1"
        assert effects[5]["trade"] == "binance-spott4" and effects[5]["cash"] == "198.9192"
        assert effects[7] == dict(owner="example-paper", kind="PAPER_QUOTE_FEE_REPORTED_V1", trade="binance-spott3",
                                  asset="USDT", reserved="0.0202", consumed="0.0202", released="0",
                                  position="1.0", cash="198.8990")
    assert len(value["signals"]) == 2 + int(idle_first)
    assert value["signals"][-1]["actions"] == [dict(kind="NO_ORDER")]
    sell, = value["signals"][-2]["actions"]
    assert sell["kind"] == "PLACE_IOC" and sell["side"] == "SELL"
    if idle_first:
        assert value["signals"][0]["actions"] == [dict(kind="NO_ORDER")]
    return value, sha256(raw).hexdigest()


def behavior(path, rust, idle_first=False, first_fee=False):
    value, digest = _read(path, False, idle_first, first_fee)
    assert value["manifest"] == "b23282b418277af3e9333900ed3e41f56bd68c914e3b660f909ebebb8c1e42cc"
    assert value["callback"] == interleaved_callback(rust)
    assert value["program"] == (
        "8634876612f3806a4e83f0bf29268ea4208ea80cf7dfc73c567f17a822cd6a91" if rust else
        "94a7bbd517a5021a4548dab0820cc83a3fa4fa42af48b3b4a340e6d0d3a442d9")
    print("Rust process" if rust else "Python", "reference SHA256", digest)
    return {k: v for k, v in value.items() if k not in ("program", "callback")}


def snapshot_behavior(path, idle_first, first_fee=False):
    value, digest = _read(path, True, idle_first, first_fee)
    assert value["program"] == "fc2d811eda3369bdc9b282d42d95b07a0ddbf02ae808a3386ffa8df101552f77"
    assert value["manifest"] == "0486253c60a951e1b843465e80a66ad1add492402bc24b94003ce1f81b490b21"
    assert value["callback"] is None and value["visible"] == []
    samples = 5 if idle_first else 4
    assert value["snapshot"] == dict(
        plan_digest="7f72a14e0120c7d5568e04a88b87a0cd709e3ed6c76f8b13deed77cdaab35376",
        accumulator=dict(period=2, schema="ema-standard/1", samples=samples, value="100.44444444"),
        status="READY", updates=samples, value="100.44444444")
    actions = [dict(kind="PLACE_IOC", venue="binance-spot", product="SPOT", instrument="BTCUSDT",
                    side="BUY", price="101", qty=qty) for qty in ("0.4", "0.6")]
    opening = []
    for seq, qty, orders in ((5, "54", actions), (6, "52", [dict(kind="NO_ORDER")])):
        book = dict(instrument="BTCUSDT", last_price=None, bids=[dict(price="100", qty=qty), dict(price="99", qty="30")],
                    asks=[dict(price=p, qty="50") for p in ("101", "102")])
        opening.append(dict(sequence=seq, book=book, actions=orders))
    assert value["opening"] == opening
    print("Built-in reference SHA256", digest)
    return value


def compare(python, rust, *, builtin=None, idle_first=False, first_fee=False):
    expected = behavior(python, False, idle_first, first_fee)
    actual = behavior(rust, True, idle_first, first_fee)
    assert _canonical(expected) == _canonical(actual), [k for k in expected if expected[k] != actual[k]]
    assert [len(actual[k]) for k in ("orders", "domain", "visible", "signals")] == [
        4, 9 + int(first_fee), 7, 2 + int(idle_first)]
    assert actual["account"] == dict(cash_free="299.2985", base_free="0", position="0", projected_position="0")
    print("PASS identical manifest, orders, domain, visible callbacks, signals and account",
          sha256(_canonical(actual)).hexdigest())
    if builtin is not None:
        snapshot = snapshot_behavior(builtin, idle_first, first_fee)
        common = {key: actual[key] for key in ("orders", "domain", "signals", "account")}
        assert _canonical(common) == _canonical({k: snapshot[k] for k in common})
        print("PASS three Workers share orders, domain, signals and account", sha256(_canonical(common)).hexdigest())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("python", type=Path)
    parser.add_argument("rust", type=Path)
    parser.add_argument("--builtin", type=Path, help="Also compare the built-in snapshot control")
    parser.add_argument("--idle-first", action="store_true", help="Require a NO_ORDER before the first sale")
    parser.add_argument("--first-fee", action="store_true", help="Require a separate first charge after t4")
    args = parser.parse_args()
    if not __debug__:
        parser.error("This test requires Python assertions")
    compare(args.python, args.rust, builtin=args.builtin, idle_first=args.idle_first, first_fee=args.first_fee)
