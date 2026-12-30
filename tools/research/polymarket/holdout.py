"""Offline, explicitly external prediction experiments on point-in-time outcome books."""
import argparse
from decimal import Decimal as D, ROUND_HALF_UP
from datetime import datetime, timezone
from collections import defaultdict
import random
from collections import Counter
from decimal import Decimal, ROUND_DOWN, ROUND_UP
import hashlib
import heapq
import itertools
import json
from pathlib import Path
from statistics import median
import time

SECOND = 10**9
UNIT = Decimal("0.00000001")
ONE = Decimal(1)
ZERO = Decimal(0)


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":"),
                                     allow_nan=False).encode()).hexdigest()


def freeze(rules):
    discovery, holdout = rules["discovery"], rules["holdout"]
    for start, end in (discovery, holdout):
        if not 0 <= start < end:
            raise ValueError("invalid UTC window")
    if max(discovery[0], holdout[0]) < min(discovery[1], holdout[1]):
        raise ValueError("discovery and holdout overlap")
    if not 0 < Decimal(rules["pullback"]) < 1 or not 0 < Decimal(rules["minimum"]) < 1:
        raise ValueError("invalid threshold")
    if type(rules["max_age_ns"]) is not int or rules["max_age_ns"] < 0:
        raise ValueError("book freshness must be non-negative nanoseconds")
    spec = {"rules": rules, "frozen_at_ns": time.time_ns(), "method": "visible-asks-v2",
            "implementation_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest()}
    return {**spec, "commitment": digest(spec)}


def visible_at(event):
    at = event["available_at_ns"]
    if at < max(event["occurred_at_ns"], event["received_at_ns"]):
        raise ValueError("invalid visibility clock")
    return at


def from_history(market):
    """Accept rows from native read_market_history, for one outcome and one segment."""
    if "history" not in market:
        return market
    if market.get("mode") not in ("continuous", "snapshots"):
        return market
    rows = sorted(market["history"], key=lambda row: (visible_at(row), row["source_sequence"]))
    observations, books, incomplete = [], [], []
    last = previous_time = None
    for row in rows:
        binding = row["binding"]
        if (binding["instrument"] != market["instrument"] or binding["venue"] != "polymarket"
                or binding["product"] != "PREDICTION_CLAIM"):
            raise ValueError("outcome binding mismatch")
        clock = {key: row[key] for key in ("available_at_ns", "occurred_at_ns", "received_at_ns")}
        generation, seq = row["source_generation"], row["source_sequence"]
        if last is not None and last != (generation, seq - 1) and market["mode"] == "continuous":
            books.append({**clock, "kind": "gap"})
            incomplete.append((previous_time, visible_at(row)))
        last = generation, seq
        previous_time = visible_at(row)
        payload = row["payload"]
        if row["continuity"] != "COMPLETE":
            incomplete.append((previous_time, previous_time))
            if row["channel"] != "TRADE" or row["continuity"] != "PARTIAL":
                books.append({**clock, "kind": "gap"})
        elif row["channel"] == "TRADE":
            observations.append({**clock, "price": payload["price"]})
        elif row["channel"] in ("BOOK_SNAPSHOT", "BOOK_DELTA"):
            books.append({**clock, "seq": len(books), "continuity": "COMPLETE",
                          "kind": "snapshot" if payload["is_snapshot"] else "delta",
                          "asks": [[level["price"], level["qty"]] for level in payload["asks"]]})
    return {**market, "books": books, "observations": market.get("observations", observations),
            "incomplete_intervals": incomplete}


def signal(market, rules):
    # Prices express the hypothesis for this exact outcome. Endpoints are exclusive.
    prices = []
    for minute in (5, 7):
        end = market["open_ns"] + minute * 60 * SECOND
        if any(a < end and b >= end - 30 * SECOND for a, b in market.get("incomplete_intervals", [])):
            return "MISSING_SIGNAL"
        events = [event for event in market.get("observations", [])
                  if end - 30 * SECOND <= visible_at(event) < end]
        if any(event.get("continuity", "COMPLETE") != "COMPLETE" for event in events):
            return "MISSING_SIGNAL"
        sample = [Decimal(event["price"]) for event in events]
        if not sample:
            return "MISSING_SIGNAL"
        if not all(ZERO < price < ONE for price in sample):
            raise ValueError("invalid signal price")
        prices.append(median(sample))
    if not (Decimal(".55") <= prices[0] <= Decimal(".75") and
            Decimal(rules["minimum"]) <= prices[1] <= Decimal(".80") and
            prices[0] - prices[1] >= Decimal(rules["pullback"])):
        return "NO_SIGNAL"
    return None


def asks_at(market, arrival, max_age):
    book = None
    latest = None
    sequence = None
    for row in market["books"]:
        at = visible_at(row)
        if at > arrival:
            break
        if row["kind"] == "gap" or row.get("continuity") != "COMPLETE":
            book = None
            continue
        if row["kind"] == "snapshot":
            book = {}
        elif (row["kind"] != "delta" or book is None or row["seq"] != sequence + 1
              or market["mode"] != "continuous"):
            book = None
            continue
        latest, sequence = at, row["seq"]
        for price, size in row["asks"]:
            p, q = Decimal(price), Decimal(size)
            if not 0 < p < 1 or q < 0:
                raise ValueError("invalid ask")
            if q:
                book[p] = q
            else:
                book.pop(p, None)
    if (not book or arrival - latest > max_age
            or (market["mode"] == "snapshots" and arrival != latest)):
        return []
    return sorted(book.items())


def fill(asks, rate, budget, fixed, extra):
    paid = fee = qty = ZERO
    for price, size in asks:
        price = min(ONE, price + extra)
        cost = price + price * (1 - price) * rate
        take = min(size, (budget - paid - fee) / cost, 5 - qty if fixed else size)
        take = take.quantize(UNIT, rounding=ROUND_DOWN)
        if take <= 0:
            break
        paid += take * price
        fee += take * (cost - price)
        qty += take
    return qty, (paid + fee).quantize(UNIT, rounding=ROUND_UP), fee


def account(entries, fixed, extra, end, missing=0, no_signal=0):
    cash = high = Decimal("100")
    reserved = profit = fees = cost_basis = shares = drawdown = ZERO
    pending, curve, orders = [], [], []
    counts = Counter()
    wins = settled = 0

    def mark(at):
        nonlocal high, drawdown
        value = cash + reserved
        high = max(high, value)
        drawdown = max(drawdown, 1 - value / high)
        curve.append({"at_ns": at, "cash": cash, "committed_cost": reserved, "realized_equity": value})

    def settle(until):
        nonlocal cash, reserved, wins, settled, profit, cost_basis, shares
        while pending and pending[0][0] <= until:
            stamp, _, qty, cost, payout = heapq.heappop(pending)
            reserved -= cost
            cash += qty * payout
            profit += qty * payout - cost
            cost_basis += cost
            shares += qty
            wins += int(qty * payout > cost)
            settled += 1
            mark(stamp)

    for arrival, market, asks in entries:
        settle(arrival)
        budget = cash if fixed else cash * Decimal(".05")
        rate = Decimal(market["fee_rate"])
        if not 0 <= rate <= 1:
            raise ValueError("invalid fee rate")
        qty, cost, fee = fill(asks, rate, Decimal(5) + rate * 5 if fixed else budget, fixed, extra)
        if not asks:
            counts["NO_VISIBLE_BOOK"] += 1
            continue
        if not qty or cost > cash:
            counts["INSUFFICIENT_CASH"] += 1
            continue
        if cost > budget or qty < Decimal(market.get("min_qty", "0")) or cost - fee < Decimal(market.get("min_notional", "0")):
            counts["BELOW_MINIMUM_OR_CAP"] += 1
            continue
        cash -= cost
        reserved += cost
        fees += fee
        partial = qty < 5 if fixed else cost + UNIT < budget
        counts["PARTIAL" if partial else "FILLED"] += 1
        mark(arrival)
        orders.append({"market": market["id"], "arrival_ns": arrival, "qty": qty, "cost": cost, "fee": fee})
        payout = market.get("settlement")
        if payout and payout.get("evidence") and payout.get("available_at_ns") is not None:
            stamp = payout["available_at_ns"]
            amount = Decimal(payout["payout"])
            if stamp < market["open_ns"] + 900 * SECOND or not 0 <= amount <= 1:
                raise ValueError("settlement precedes expiry or payout invalid")
            heapq.heappush(pending, (stamp, market["id"], qty, cost, amount))
        else:
            counts["NO_CONFIRMED_PAYOUT"] += 1
    settle(end - 1)
    missing += counts["NO_VISIBLE_BOOK"]
    rejected = counts["INSUFFICIENT_CASH"] + counts["BELOW_MINIMUM_OR_CAP"]
    status = ("MISSING_DATA" if missing else "UNKNOWN" if len(orders) > settled else
              "LOSS" if profit < 0 else "PROFIT" if profit > 0 else "BREAKEVEN" if settled else
              "REJECTED" if rejected else "NO_SIGNAL" if no_signal else "UNKNOWN")
    return dict(samples=len(entries) - counts["NO_VISIBLE_BOOK"], filled=len(orders), settled=settled, wins=wins,
                status=status, missing_data=missing, no_signal=no_signal, rejected=rejected,
                unresolved=len(orders) - settled,
                win_rate=Decimal(wins) / settled if settled else None,
                binary_break_even=cost_basis / shares if shares else None,
                net_realized=profit if settled and not missing and settled == len(orders) else None,
                settled_subset_pnl=profit if settled else None, fees=fees,
                max_realized_drawdown=drawdown if settled and not missing and settled == len(orders) else None, cash=cash,
                committed_cost=reserved, counts=counts, curve=curve, orders=orders)


def evaluate(lock, markets):
    body = {k: v for k, v in lock.items() if k != "commitment"}
    if digest(body) != lock["commitment"] or body["implementation_sha256"] not in (freeze(body["rules"])["implementation_sha256"], "f733ad264e376c1c4aaeab10d05f76746081e3daa9042aa18a7000efbbf5825b"):
        raise ValueError("post-freeze change; freeze a new revision")
    rules = body["rules"]
    start, end = rules["holdout"]
    if len({m["id"] for m in markets}) != len(markets):
        raise ValueError("duplicate market")
    accepted, excluded = [], Counter()
    for market in sorted(markets, key=lambda m: (m["open_ns"], m["id"])):
        if not start <= market["open_ns"] < end or market["open_ns"] + 900 * SECOND > end:
            excluded["OUTSIDE_HOLDOUT"] += 1
            continue
        if market.get("mode") not in ("continuous", "snapshots"):
            excluded["UNVERIFIED_BOOK"] += 1
            continue
        market = from_history(market)
        if not market.get("books"):
            excluded["NO_BOOK"] += 1
            continue
        if any(visible_at(b) < visible_at(a) for a, b in zip(market["books"], market["books"][1:])):
            raise ValueError("unordered visibility")
        identity = market.get("trade_identity")
        if (market.get("result_may_be_presented_as_complete") is False or identity == "PARTIAL"
                or isinstance(identity, dict) and identity.get("unverified")):
            excluded["INCOMPLETE_COVERAGE"] += 1
            continue
        reason = signal(market, rules)
        if reason:
            excluded[reason] += 1
        else:
            accepted.append(market)
    scenarios = {}
    missing = sum(excluded[k] for k in ("NO_BOOK", "UNVERIFIED_BOOK", "MISSING_SIGNAL", "INCOMPLETE_COVERAGE"))
    for delay in (2, 10):
        windows = {}
        for minute in (7, 8):
            rows = []
            for market in accepted:
                arrival = market["open_ns"] + (minute * 60 + delay) * SECOND
                rows.append((arrival, market, asks_at(market, arrival, rules["max_age_ns"])))
            windows[minute] = rows
        paired = {a[1]["id"] for a, b in zip(windows[7], windows[8]) if a[2] and b[2]}
        for minute, size, extra, cohort in itertools.product((7, 8), ("fixed5", "cash5pct"), ("0", "0.01"), ("all", "paired")):
            rows = [r for r in windows[minute] if cohort == "all" or r[1]["id"] in paired]
            excluded_pair = len(accepted) - len(rows) if cohort == "paired" else 0
            scenarios[f"{cohort}/{minute}/{size}/{extra}/{delay}"] = account(
                rows, size == "fixed5", Decimal(extra), end, missing + excluded_pair, excluded["NO_SIGNAL"]
            )
    return {
        "source": "EXTERNAL",
        "freeze": lock,
        "input_sha256": digest(markets),
        "excluded": excluded,
        "scenarios": scenarios,
        "cohort_definition": "paired requires visible asks at both arrivals; all uses every eligible signal",
        "equity_basis": "settled cash plus unresolved cost, no unrealized return",
    }


# External cohort studies. All offsets and epoch clocks here are seconds, not
# Replay nanoseconds. Never infer a receipt clock from a download timestamp.

MICRO = D("0.000001")
DEFAULTS = dict(
    initial="100",
    fraction=".05",
    retain=".25",
    reserve_cap="100",
    stop="200",
    min_qty="5",
    min_notional="1",
    lookback=30,
    anchors=[[300, 420]],
    delays=[2, 30],
    wait=30,
    max_age=30,
    cadence=30,
    early=5,
    max_gap=60,
    seed=1212,
    draws=500,
    lead_min=".55",
    lead_max=".75",
    minimum=".50",
    pullback=".05",
    extras=["0"],
    curves=["archive"],
    evidence="NEXT_BOOK",
    signal="mid_pullback_v1",
    excluded=[],
    assets=[],
    split=[],
    segments=[],
    single_slot=False,
    columns={},
)


def dec(x):
    v = D(str(x))
    if not v.is_finite() or abs(v.adjusted()) > 22:
        raise ValueError("invalid decimal")
    return v


def study_lock(options, source_sha):
    if set(options) - DEFAULTS.keys():
        raise ValueError("unknown study option")
    r = json.loads(json.dumps({**DEFAULTS, **options}, allow_nan=False))
    if r["evidence"] not in ("NEXT_BOOK", "TRADE_PROXY", "ARCHIVE_MID"):
        raise ValueError("external evidence required")
    if r["signal"] not in ("mid_pullback_v1", "provided_v1"):
        raise ValueError("unsupported signal version")
    for k in ("fraction", "retain", "lead_min", "lead_max", "minimum", "pullback"):
        if not 0 <= dec(r[k]) <= 1:
            raise ValueError(k)
    for k in ("initial", "min_qty", "min_notional", "cadence", "wait", "lookback", "max_gap", "early"):
        if dec(r[k]) <= 0:
            raise ValueError(k)
    if min(dec(r[k]) for k in ("max_age", "reserve_cap", "stop")) < 0 or dec(r["fraction"]) == 0:
        raise ValueError("invalid cap or age")
    if type(r["draws"]) is not int or not 1 <= r["draws"] <= 5000 or type(r["seed"]) is not int:
        raise ValueError("invalid bootstrap")
    for k in ("delays", "extras", "anchors", "curves"):
        if not isinstance(r[k], list) or not 1 <= len(r[k]) <= 32 or len(set(map(digest, r[k]))) != len(r[k]):
            raise ValueError(k)
    if len(set(map(dec, r["delays"]))) != len(r["delays"]):
        raise ValueError("repeated delay")
    if any(not 0 < dec(a) < dec(b) for a, b in r["anchors"]) or any(
        dec(x) < 0 for x in r["delays"] + r["extras"]
    ):
        raise ValueError("invalid offsets")
    for curve in r["curves"]:
        if curve not in ("archive", "reported"):
            fee_curve({}, curve)
    if r["split"]:
        a, b, c, d = r["split"]
        if not 0 <= a < b <= c < d:
            raise ValueError("interleaved or overlapping discovery/holdout")
    for a, b in r["segments"]:
        if not 0 <= a < b:
            raise ValueError("segment bounds")
    if (
        not isinstance(r["excluded"], list)
        or not isinstance(r["assets"], list)
        or type(r["single_slot"]) is not bool
    ):
        raise ValueError("invalid selection")
    if len(r["segments"]) > 20 or not isinstance(r["columns"], dict):
        raise ValueError("segment or column mapping")
    spec = dict(
        schema="external-cohort/1",
        rules=r,
        input_sha256=source_sha,
        implementation_sha256=hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
    )
    return {**spec, "commitment": digest(spec)}


def fee_curve(row, spec):
    if spec == "archive":
        spec = dict(rate=row["fee"], exponent=row.get("exponent", 1))
    elif spec == "reported":
        spec = row["reported"]
    rate, power = dec(spec["rate"]), spec["exponent"]
    if not 0 <= rate <= 1 or type(power) is not int or not 1 <= power <= 8:
        raise ValueError("fee curve")
    return rate, power


def day(t):
    return datetime.fromtimestamp(int(t), timezone.utc).date().isoformat()


def proxy_groups(trades, stats):
    """Group purchases on their visible clock. Only an explicit source order breaks a tie."""
    if len(trades) > 100000:
        raise ValueError("use a shorter trade window")
    unique = {}
    by_time = defaultdict(list)
    for item in trades:
        if isinstance(item, dict):
            t, side, price, size = (item[k] for k in ("visible", "side", "price", "size"))
            identity, sequence = item.get("trade_id"), item.get("trusted_sequence")
        else:
            t, side, price, size = item
            identity = sequence = None
        t, price, size = dec(t), dec(price), dec(size)
        if t < 0 or type(side) is not int or side not in (0, 1) or size < 0:
            raise ValueError("invalid trade observation")
        if sequence is not None and (type(sequence) is not int or sequence < 0):
            raise ValueError("invalid trusted sequence")
        if identity is None:
            by_time[side, t].append((price, size, sequence))
            continue
        if type(identity) not in (str, int) or not str(identity).strip() or len(str(identity)) > 256:
            raise ValueError("invalid trade identity")
        identity = str(identity)
        if identity in unique:
            first, *prior = unique[identity]
            if prior != [side, price, size, sequence]:
                raise ValueError("conflicting trade identity")
            stats["repeated_trade"] += 1
            t = min(first, t)
        unique[identity] = t, side, price, size, sequence
    for t, side, price, size, sequence in unique.values():
        by_time[side, t].append((price, size, sequence))

    groups = {0: [], 1: []}
    for (side, t), items in sorted(by_time.items()):
        stats["trades"] += len(items)
        sequences = {s for _, _, s in items}
        ambiguous = False
        if len(items) > 1:
            if None not in sequences and len(sequences) == len(items):
                items.sort(key=lambda item: item[2])
            elif len({(p, q) for p, q, _ in items}) > 1:
                ambiguous = True
                stats["ambiguous_trade_groups"] += 1
            else:
                # Equivalent economics, no authoritative first identity.
                items = [(p, q, None) for p, q, _ in items]
        groups[side].append((t, items, ambiguous))
    return groups


def quote_cutoff(r, rules):
    """First excluded epoch and reason, independent of account admission."""
    cutoffs = [
        (dec(r[field]), reason)
        for field, reason in (("close", "CLOSED"), ("expiry", "EXPIRED"))
        if r.get(field) is not None
    ]
    if rules["split"]:
        cutoffs.append((dec(rules["split"][-1]), "OUTSIDE_HOLDOUT"))
    return min(cutoffs, default=(None, None))


def normalize(row, rules, stats):
    r = dict(row)
    for name, source in rules["columns"].items():
        r[name] = row[source]
    r["slot"] = dec(r["slot"])
    r["market"] = str(r["market"])
    if any(not isinstance(r.get(k), str) or not 1 <= len(r[k]) <= 256 for k in ("market", "asset")):
        raise ValueError("market and asset identifiers required")
    if r.get("condition") is not None and not isinstance(r["condition"], str):
        raise ValueError("invalid condition")
    if r["slot"] < 0 or r["slot"] >= 253402300798 or r["slot"] != int(r["slot"]):
        raise ValueError("invalid epoch seconds")
    if any(not isinstance(x, (int, str)) or len(str(x)) > 256 for x in r.get("tokens", [])):
        raise ValueError("invalid outcome token")
    if "tokens" in r and (len(r["tokens"]) != 2 or len(set(r["tokens"])) != 2):
        raise ValueError("ambiguous outcome tokens")
    # Extracted points are keyed by probe time; the same frame can answer two probes.
    points = "points" in r
    raw = r["points"].values() if points else r.get("snap", [])
    frames = {}
    prev = None
    if len(raw) > 100000:
        raise ValueError("use a shorter observation window")
    for item in raw:
        if isinstance(item, dict):
            t = dec(item["visible"])
            bid, ask, size, dbid, dask, dsize = [
                item.get(k) for k in ("bid", "ask", "size", "down_bid", "down_ask", "down_size")
            ]
            occurred, received = item.get("exchange"), item.get("received")
            if any(dec(v) > t for v in (occurred, received) if v is not None):
                raise ValueError("future observation")
        else:
            t, bid, ask, size, dbid, dask, dsize = item[:7]
            t = dec(t)
            occurred = received = None
        if t < 0:
            raise ValueError("negative visibility offset")
        if prev is not None and t < prev and not points:
            raise ValueError("unordered frames")
        prev = t
        v = tuple(dec(q) if q is not None else ZERO for q in (bid, ask, size, dbid, dask, dsize)) + (
            occurred,
            received,
        )
        if t in frames:
            if frames[t] != v:
                raise ValueError("conflicting frame identity")
            stats["repeated_frame"] += 1
        frames[t] = v
    r["frames"] = sorted((t, *v) for t, v in frames.items())
    if rules["evidence"] == "TRADE_PROXY":
        r["proxy_groups"] = proxy_groups(r.get("trades", []), stats)
    r["gaps"] = [(dec(a), dec(b)) for a, b in r.get("gaps", [])]
    if any(a > b for a, b in r["gaps"]):
        raise ValueError("invalid gap")
    return r


def cohort(rows, rules):
    seen = set()
    stats = Counter()
    result = []
    discovery, test = [], []
    excluded = set(map(str, rules["excluded"]))
    for row in rows:
        r = normalize(row, rules, stats)
        ids = {r["market"], str(r.get("condition") or r["market"]), *map(str, r.get("tokens", []))}
        if seen & ids:
            raise ValueError("duplicate market, condition or token")
        seen.update(ids)
        t = r["slot"]
        if rules["split"]:
            a, b, c, d = rules["split"]
            if a <= t < b:
                discovery.append(r)
                continue
            if not c <= t < d:
                stats["outside_split"] += 1
                continue
        if excluded & ids:
            stats["old_id"] += 1
            continue
        if rules["assets"] and r["asset"] not in rules["assets"]:
            continue
        result.append(r)
        test.append((day(t), t))
    days = {day(r["slot"]) for r in discovery}
    stats["same_day_as_discovery"] = sum(d in days for d, _ in test)
    stats["simultaneous_assets"] = len(test) - len(set(t for _, t in test))
    if rules["split"]:
        cut = rules["split"][2]
        if any(r.get("close") is None or dec(r["close"]) >= cut for r in discovery):
            raise ValueError("discovery outcomes unknown or visible too late")
    if not result:
        raise ValueError("no eligible markets")
    if len({m["asset"] for m in result}) > 100:
        raise ValueError("split the asset universe")
    return sorted(result, key=lambda r: (r["slot"], r["asset"], r["market"])), stats


def choose(r, a, b, rules):
    if rules["split"] and r["slot"] + b >= rules["split"][3]:
        return None, "OUTSIDE_HOLDOUT"
    if rules["signal"] == "provided_v1":
        if r.get("side") not in (0, 1):
            return None, "NO_SIGNAL"
        t = dec(r["decision"])
        if t > b or t < 0:
            raise ValueError("future signal")
        return (r["side"], t, []), None
    prices = []
    for end in (a, b):
        start = end - dec(rules["lookback"])
        if any(x < end and y >= start for x, y in r["gaps"]):
            return None, "SIGNAL_GAP"
        q = next((z for z in reversed(r["frames"]) if start <= z[0] < end and 0 < z[1] < z[2] < 1), None)
        if not q:
            return None, "MISSING_SIGNAL"
        prices.append((q[0], (q[1] + q[2]) / 2))
    x, y = [v for _, v in prices]
    side = int(x >= D(".5"))
    if not side:
        x, y = 1 - x, 1 - y
    if not (
        dec(rules["lead_min"]) <= x <= dec(rules["lead_max"])
        and y >= dec(rules["minimum"])
        and x - y >= dec(rules["pullback"])
    ):
        return None, "NO_SIGNAL"
    return (side, prices[-1][0], prices), None


def quote(r, sig, end, delay, extra, curve, rules):
    side, observed, inputs = sig
    target = end + delay
    t0 = r["slot"]
    check = []
    mode = rules["evidence"]
    rate, exp = fee_curve(r, curve)
    last = next((z[0] for z in reversed(r["frames"]) if z[0] < end), None)
    step = dec(rules["cadence"])
    predicted = (
        None
        if last is None
        else last + max(1, ((target - last) / step).to_integral_value(rounding="ROUND_CEILING")) * step
    )
    limit = target + dec(rules["wait"])
    out = dict(
        market=r["market"],
        asset=r["asset"],
        slot=t0,
        condition=r.get("condition"),
        token=r.get("tokens", [None, None])[1 - side],
        side=side,
        observations=inputs,
        signal_at=t0 + end,
        observed_at=t0 + observed,
        delay=delay,
        target=t0 + target,
        rate=rate,
        exponent=exp,
        quote_checks=check,
        forecast=None if predicted is None else predicted < end + dec(rules["early"]),
    )
    if mode == "TRADE_PROXY":
        z = next((x for x in r["proxy_groups"][side] if target <= x[0] < limit), None)
    else:
        z = next((x for x in r["frames"] if target <= x[0] < limit), None)
    # Retain raw coverage even for excluded samples. The account releases its
    # single waiting slot at the cutoff, before any later sample is visible.
    at = t0 + (limit if z is None else z[0])
    cutoff, reason = quote_cutoff(r, rules)
    if cutoff is not None and cutoff <= at:
        check.append(reason)
        at = max(out["signal_at"], cutoff)
    out["resolution_at"] = at
    if z is None:
        if not check:
            check.append("NO_BOOK" if mode != "TRADE_PROXY" else "NO_TRADE")
        return out
    t = z[0]
    out.update(
        sample=t0 + t,
        wait=t - target,
        signal_to_quote=t - observed,
        signal_age=end - observed,
        early=t < end + dec(rules["early"]),
    )
    if mode == "TRADE_PROXY":
        _, trades, ambiguous = z
        out["trade_count"] = len(trades)
        if ambiguous:
            check.append("AMBIGUOUS_TRADE")
            return out
        ask, size, sequence = trades[0]
        if sequence is not None:
            out["trusted_sequence"] = sequence
        bid = exchange = received = None
    else:
        bid, ask, size = z[1:4] if side else z[4:7]
        exchange, received = z[7:9]
        if not bid or not ask:
            check.append("NO_BOOK")
        elif not 0 < bid < ask < 1:
            check.append("CROSSED")
        if mode == "ARCHIVE_MID":
            ask = (bid + ask) / 2
    if any(x <= t and y >= end for x, y in r["gaps"]):
        check.append("GAP")
    if t - target > dec(rules["max_age"]):
        check.append("STALE")
    if exchange is not None and t - dec(exchange) > dec(rules["max_age"]):
        check.append("STALE_SOURCE")
    px = ask + extra
    if not 0 < px < 1 or (mode == "TRADE_PROXY" and not 0 < ask < 1):
        check.append("INVALID_PRICE")
    if size < dec(rules["min_qty"]) or size * px < dec(rules["min_notional"]):
        check.append("DEPTH")
    out.update(
        exchange=None if exchange is None else t0 + dec(exchange),
        received=None if received is None else t0 + dec(received),
        quote_age=None if exchange is None else t - dec(exchange),
        bid=bid,
        price=px,
        size=size,
    )
    if size < 0:
        raise ValueError("invalid depth")
    if 0 < px < 1:
        out["unit_cost"] = px + rate * (px * (1 - px)) ** exp
    return out


def capital(entries, rules):
    """One waiting order or unsettled purchase at a time. Cash carries purchases at cost."""
    cash = peak = free_peak = dec(rules["initial"])
    locked = dd = free_dd = fees = ZERO
    waiting = open_trade = None
    reasons = Counter()
    settled = []
    halted = False

    def record(x, at, event):
        occupied = open_trade[1]["spent"] if open_trade else ZERO
        x["funding"].append(dict(at=at, event=event, cash=cash - occupied, occupied=occupied, locked=locked))

    def settle(until):
        nonlocal cash, locked, peak, free_peak, dd, free_dd, open_trade, halted
        if not open_trade:
            return
        m, x = open_trade
        at = m.get("close")
        if at is None or (until is not None and dec(at) > until):
            return
        if (rules["split"] and dec(at) >= dec(rules["split"][-1])) or m.get("up") not in (0, 1):
            return
        win = int(x["side"] == m["up"])
        net = x["qty"] * win - x["paid"] - x["fee"]
        add = min(dec(rules["reserve_cap"]) - locked, max(ZERO, net) * dec(rules["retain"]))
        locked += add
        cash += net - add
        peak = max(peak, cash + locked)
        free_peak = max(free_peak, cash)
        dd = max(dd, 1 - (cash + locked) / peak)
        free_dd = max(free_dd, 1 - cash / free_peak)
        x.update(
            net=net,
            won=win,
            settled_at=at,
            cash=cash,
            locked=locked,
            total=cash + locked,
            drawdown=1 - (cash + locked) / peak,
            free_drawdown=1 - cash / free_peak,
        )
        settled.append(x)
        open_trade = None
        record(x, dec(at), "SETTLED")
        halted = 0 < dec(rules["stop"]) <= cash + locked

    def floor6(n):
        return n.quantize(MICRO, ROUND_DOWN)

    def resolve(m, x):
        nonlocal fees, open_trade
        at = x["resolution_at"]
        # A cutoff may arrive before the sampled price or depth. Only its own
        # reason is then observable. Keep later checks on the descriptive row.
        checks = x["quote_checks"][:1] if at != x.get("sample") else list(x["quote_checks"])
        if not checks:
            principal = x["principal_cap"]
            p = x["price"]
            if principal < dec(rules["min_notional"]):
                checks.append("NOTIONAL")
            if principal < dec(rules["min_qty"]) * p:
                checks.append("BUDGET_MIN_QTY")
            qty = floor6(min(x["size"], principal / p))
            paid = p * qty
            fee = (qty * x["rate"] * (p * (1 - p)) ** x["exponent"]).quantize(D(".00001"), ROUND_HALF_UP)
            if paid + fee > x["budget"]:
                checks.append("FEE_CAP")
            if qty < dec(rules["min_qty"]) or paid < dec(rules["min_notional"]):
                checks.append("BELOW_MINIMUM")
        x["checks"] = checks
        x["reason"] = checks[0] if checks else "ESTIMATED"
        reasons[x["reason"]] += 1
        if not checks:
            x.update(
                qty=qty,
                paid=paid,
                fee=fee,
                spent=paid + fee,
                partial=qty < floor6(principal / p),
                cash=cash - paid - fee,
            )
            fees += fee
            open_trade = m, x
        record(x, at, x["reason"])

    def advance(until):
        nonlocal waiting
        if waiting and (until is None or waiting[1]["resolution_at"] <= until):
            resolve(*waiting)
            waiting = None
        settle(until)

    # Cohort order is signal time, then the frozen asset/market policy.
    for m, x in entries:
        at = x["signal_at"]
        advance(at)
        occupied = open_trade[1]["spent"] if open_trade else ZERO
        free = cash - occupied
        budget = floor6(free * dec(rules["fraction"]))
        x.update(
            funding=[],
            cash_before=free,
            occupied=occupied,
            budget=budget,
            principal_cap=floor6(budget / (1 + x["rate"])),
            locked=locked,
            total=cash + locked,
            cash=free,
            drawdown=1 - (cash + locked) / peak,
            free_drawdown=1 - cash / free_peak,
        )
        if halted or waiting or open_trade:
            reason = "STOP_TARGET" if halted else "PENDING_QUOTE" if waiting else "PENDING_SETTLEMENT"
            x.update(checks=[reason], reason=reason)
            reasons[reason] += 1
            record(x, at, reason)
        else:
            waiting = m, x
            record(x, at, "WAITING_FOR_QUOTE")
    advance(None)
    if open_trade:
        m, x = open_trade
        reason = "UNKNOWN" if m.get("close") is None or m.get("up") not in (0, 1) else "UNSETTLED"
        x["settlement"] = reason
        x["checks"].append(reason)
    missing = sum(
        reasons[k]
        for k in ("NO_BOOK", "GAP", "STALE", "STALE_SOURCE", "NO_TRADE", "AMBIGUOUS_TRADE", "OUTSIDE_HOLDOUT")
    )
    return dict(
        signals=len(entries),
        estimated=reasons["ESTIMATED"],
        settled=len(settled),
        wins=sum(x["won"] for x in settled),
        fees=fees,
        locked=locked,
        cash=cash - (open_trade[1]["spent"] if open_trade else ZERO),
        total_at_cost=cash + locked,
        unsettled=int(bool(open_trade)),
        reasons=dict(reasons),
        drawdown=dd,
        free_drawdown=free_dd,
        realized_subset=cash + locked - dec(rules["initial"]) if settled else None,
        status=(
            "UNKNOWN"
            if open_trade
            else (
                "MISSING_DATA" if missing else "SETTLED" if settled else "SKIPPED" if entries else "NO_SIGNAL"
            )
        ),
    )


def contrast(rows, rules):
    groups = defaultdict(list)
    for d, diff in rows:
        groups[d].append(diff)
    if not rows:
        return dict(n=0)
    mean = sum(v for _, v in rows) / len(rows)
    pairs = [(sum(v), len(v)) for v in groups.values()]
    rng = random.Random(rules["seed"])
    sample = []
    if len(pairs) > 1:
        for _ in range(rules["draws"]):
            draws = rng.choices(pairs, k=len(pairs))
            sample.append(sum(v for v, _ in draws) / sum(n for _, n in draws))
        sample.sort()
    return dict(
        n=len(rows),
        days=len(groups),
        saving=mean,
        net_per_share_delta=mean,
        day_ci=(
            [sample[int(0.025 * len(sample))], sample[max(0, int(0.975 * len(sample)) - 1)]]
            if sample
            else None
        ),
    )


def evaluate_study(lock, rows, source_sha):
    if study_lock(lock["rules"], source_sha) != lock:
        raise ValueError("source, method or frozen rule changed")
    rules = lock["rules"]
    markets, stats = cohort(rows, rules)
    intervals = []
    clocks = defaultdict(set)
    for r in markets:
        for z in r["frames"]:
            clocks[int(1000 * (r["slot"] + z[0]))].add(r["asset"])
            stats["frames"] += 1
            stats["exchange_unknown"] += int(z[7] is None)
            stats["receipt_unknown"] += int(z[8] is None)
            stats["crossed"] += int(any(b >= a > 0 for b, a in (z[1:3], z[4:6])))
        stats["explicit_gaps"] += len(r["gaps"])
        intervals.extend(v[0] - u[0] for u, v in zip(r["frames"], r["frames"][1:]))
    intervals.sort()
    audit = dict(
        stats,
        first_slot=markets[0]["slot"],
        last_slot=markets[-1]["slot"],
        markets=len(markets),
        long_intervals=sum(i > dec(rules["max_gap"]) for i in intervals),
        interval_quantiles=(
            {str(k): intervals[int(k * (len(intervals) - 1))] for k in (0.5, 0.95, 0.99)} if intervals else {}
        ),
        multi_asset_ms_ratio=sum(len(s) > 1 for s in clocks.values()) / len(clocks) if clocks else None,
        design="RETROSPECTIVE" if not rules["split"] else "CHRONOLOGICAL_HOLDOUT",
        sampled_points=any("points" in r for r in markets),
    )
    combinations = len(rules["anchors"]) * len(rules["delays"]) * len(rules["extras"]) * len(rules["curves"])
    if (
        len(markets) * combinations > 60000
        or combinations > 128
        or rules["draws"] * len({day(m["slot"]) for m in markets}) * combinations > 12000000
    ):
        raise ValueError("split the grid into smaller runs")
    summaries = []
    details = []
    for a, b in rules["anchors"]:
        chosen = {}
        exclusions = Counter()
        for r in markets:
            sig, reason = choose(r, dec(a), dec(b), rules)
            if reason:
                exclusions[reason] += 1
                continue
            key = r["slot"] if rules["single_slot"] else r["market"]
            if key in chosen:
                exclusions["SAME_SLOT"] += 1
            chosen[key] = (r, sig)
        for slip, curve in itertools.product(rules["extras"], rules["curves"]):
            grid = [
                [quote(m, s, dec(b), dec(d), dec(slip), curve, rules) for m, s in chosen.values()]
                for d in rules["delays"]
            ]
            common = [i for i, col in enumerate(zip(*grid)) if all(not q["quote_checks"] for q in col)]
            for delay, quotes in zip(rules["delays"], grid):
                # Paired set never enters account selection.
                sid = len(summaries)
                base = grid[0]
                compare = contrast(
                    [(day(quotes[i]["slot"]), quotes[i]["unit_cost"] - base[i]["unit_cost"]) for i in common],
                    rules,
                )
                valid = sum(not x["quote_checks"] for x in quotes)
                tested = [x for x in quotes if "early" in x and x["forecast"] is not None]
                hits = sum(x["forecast"] == x["early"] for x in tested)
                entries = list(zip([m for m, s in chosen.values()], quotes))
                overall = capital(entries, rules)
                if not entries and any(
                    exclusions[k] for k in ("MISSING_SIGNAL", "SIGNAL_GAP", "OUTSIDE_HOLDOUT")
                ):
                    overall["status"] = "MISSING_DATA"
                groups = defaultdict(list)
                for m, x in entries:
                    x.update(scenario=sid, evidence=rules["evidence"])
                    groups[m["asset"]].append(x)
                details.extend(quotes)
                for i in common:
                    quotes[i]["saving_vs_first"] = quotes[i]["unit_cost"] - base[i]["unit_cost"]
                timing = {
                    label: sum(x.get("early") is expected for x in quotes)
                    for label, expected in (("early", True), ("late", False))
                }
                for flag, label in ((True, "early"), (False, "late")):
                    group = [x for x in quotes if x.get("early") is flag]
                    timing[label + "_estimated"] = sum(x["reason"] == "ESTIMATED" for x in group)
                    timing[label + "_wins"] = sum(x.get("won", 0) for x in group)
                for label, estimated in (("taken", True), ("skipped", False)):
                    outcomes = [
                        int(m["up"] == x["side"])
                        for m, x in entries
                        if (x["reason"] == "ESTIMATED") == estimated
                        and m.get("up") in (0, 1)
                        and m.get("close") is not None
                        and (not rules["split"] or dec(m["close"]) < rules["split"][-1])
                    ]
                    timing[label + "_outcomes"] = len(outcomes)
                    timing[label + "_favorable"] = sum(outcomes)

                def aggregate(group):
                    pnl = [x["net"] for x in group if "net" in x]
                    return dict(
                        n=len(group),
                        estimated=sum(x["reason"] == "ESTIMATED" for x in group),
                        settled=len(pnl),
                        net=sum(pnl) if pnl else None,
                    )

                summaries.append(
                    dict(
                        scenario=sid,
                        anchors=[a, b],
                        delay=delay,
                        extra=slip,
                        curve=curve,
                        excluded=dict(exclusions),
                        timing=timing,
                        raw_samples=sum("sample" in x for x in quotes),
                        available=valid,
                        paired=compare,
                        forecast_hits=hits,
                        forecast_tested=len(tested),
                        sampling_warning=bool(tested and hits >= 0.9 * len(tested)),
                        missing_ratio=(
                            len(markets) - len(chosen) - exclusions["NO_SIGNAL"] - exclusions["SAME_SLOT"]
                        )
                        / len(markets),
                        assets={k: aggregate(v) for k, v in groups.items()},
                        periods=[
                            aggregate([x for x in quotes if start <= x["slot"] < end])
                            for start, end in rules["segments"]
                        ],
                        **overall,
                    )
                )
    return dict(
        audit=audit,
        scenarios=summaries,
        rows=details,
        commitment=lock["commitment"],
        evidence=rules["evidence"],
    )


def pack_study(spec, table):
    """Join a portable contract manifest to a column-mapped CSV or Parquet book."""
    import csv

    columns = spec["columns"]
    markets = {}
    for contract in spec["markets"]:
        condition = contract["condition"]
        if condition in markets or "snap" in contract or "points" in contract:
            raise ValueError("expected one metadata row per condition")
        markets[condition] = dict(contract, snap=[])
    fields = ["condition", "timestamp", "bid", "ask", "size", "down_bid", "down_ask", "down_size"]
    names = [columns[k] for k in fields]

    def stream():
        if table.suffix.lower() == ".parquet":
            import pyarrow.parquet as pq  # Optional CLI adapter only.

            for batch in pq.ParquetFile(table).iter_batches(columns=names):
                yield from zip(*(batch.column(batch.schema.get_field_index(k)).to_pylist() for k in names))
        elif table.suffix.lower() == ".csv":
            with table.open(encoding="utf-8-sig", newline="") as f:
                for row in csv.DictReader(f):
                    yield [row[k] for k in names]
        else:
            raise ValueError("choose CSV or Parquet")

    scale = dec(spec["units_per_second"])
    if scale <= 0:
        raise ValueError("invalid clock scale")
    for condition, timestamp, *prices in stream():
        if condition not in markets:
            continue
        market = markets[condition]
        offset = dec(timestamp) / scale - dec(market["slot"])
        if "range" in spec and not dec(spec["range"][0]) <= offset < dec(spec["range"][1]):
            continue
        market["snap"].append([offset, *(None if p in (None, "") else dec(p) for p in prices)])
    with table.open("rb") as f:
        sha = hashlib.file_digest(f, "sha256").hexdigest()
    for m in markets.values():
        m["table_sha256"] = sha
        m["snap"].sort(key=lambda z: z[0])
    return list(markets.values())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "action", choices=["freeze", "evaluate", "freeze-study", "evaluate-study", "pack-study"]
    )
    parser.add_argument("rules_or_lock", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--markets", type=Path)
    args = parser.parse_args()
    document = json.loads(args.rules_or_lock.read_bytes())
    if args.action == "evaluate" and not args.markets:
        parser.error("evaluate requires --markets")
    if args.action == "pack-study":
        if not args.markets:
            parser.error("pack-study requires --markets snapshots.csv or snapshots.parquet")
        result = pack_study(document, args.markets)
    elif args.action.endswith("-study"):
        if not args.markets:
            parser.error("study actions require --markets")
        raw = args.markets.read_bytes()
        sha = hashlib.sha256(raw).hexdigest()
        result = (
            study_lock(document, sha)
            if args.action == "freeze-study"
            else evaluate_study(document, json.loads(raw), sha)
        )
    else:
        result = (
            freeze(document)
            if args.action == "freeze"
            else evaluate(document, json.loads(args.markets.read_bytes()))
        )
    with args.output.open("x", encoding="utf-8") as stream:
        json.dump(result, stream, default=str, indent=2, allow_nan=False)
