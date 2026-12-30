"""Read-only event-time projections. No trading, re-evaluation or chart metadata on the feed."""

from bisect import bisect_left
from collections import Counter, defaultdict
from decimal import Decimal as D
import csv
import hashlib
import io
import json
from pathlib import Path
from statistics import median

from myrmeon_mcp_rustbridge import BridgeError
from myrmeon_mcp_workbench import EVENT_LAYERS

NS = 1_000_000_000
MAX_ROWS = 10000
MAX_POINTS = 240


def num(value):
    x = D(str(value))
    if not x.is_finite() or abs(x) > D("1e50"):
        raise ValueError("invalid observation")
    return x


def sec(ns):
    return float(D(ns) / NS)


def q(sorted_values, f):
    idx = (len(sorted_values) - 1) * f
    i = int(idx)
    a = sorted_values[i]
    return a + (sorted_values[min(i + 1, len(sorted_values) - 1)] - a) * (idx - i)


def aligned(series, step, absolute=False):
    """One vote per event per [a, b) bin. Zero is always excluded from the reference."""
    cells = defaultdict(list)
    total = usable = 0
    for samples, gaps, direction in series:
        total += 1
        last = {}
        for t, value in samples:
            index = t // step
            if -6 <= index < 6 and value is not None:
                last[index] = value
        if -1 not in last or (not absolute and last[-1] <= 0):
            continue
        # Never calculate a movement across an attested data gap.
        for i in list(last):
            if any(a < max(0, i + 1) * step and b >= min(-1, i) * step for a, b in gaps):
                del last[i]
        if -1 not in last:
            continue
        usable += 1
        for i, value in last.items():
            move = value - last[-1] if absolute else (value / last[-1] - 1) * 10000 * direction
            cells[i].append(float(move))
    bins = []
    for i in range(-6, 6):
        values = sorted(cells[i])
        item = dict(start=sec(i * step), end=sec((i + 1) * step), n=len(values))
        if values:
            item.update(
                mean=sum(values) / len(values),
                median=median(values),
                lower=q(values, 0.25),
                upper=q(values, 0.75),
            )
        bins.append(item)
    return dict(total=total, usable=usable, bins=bins, unit="DELTA" if absolute else "BPS")


def trace(name, kind, points, gaps=(), continuous=False):
    # Thinned traces are independent samples. No long connections across omitted observations.
    n = len(points)
    if n > MAX_POINTS:
        points = [points[(n - 1) * i // (MAX_POINTS - 1)] for i in range(MAX_POINTS)]
    return dict(
        name=name,
        kind=kind,
        count=n,
        continuous=continuous and n <= MAX_POINTS and not gaps,
        points=[[sec(t), *[float(v) if v is not None else None for v in values]] for t, *values in points],
        gaps=[[sec(a), sec(b)] for a, b in gaps[:40]],
        gap_count=len(gaps),
    )


def summary(events, times):
    return dict(
        reasons=dict(Counter(r["reason"] for r in events)),
        timed=len(times),
        median_seconds=median(times) if times else None,
    )


def mark(name, t, price=None):
    return dict(name=name, seconds=sec(t), price=float(price) if price is not None else None)


def timestamp(t):
    scaled = num(t) * NS
    if scaled != int(scaled):
        raise ValueError("sub-nanosecond event")
    return int(scaled)


def prediction(data, lock, rows, source, module, args):
    """The frozen export decides membership and estimates. Raw frames provide context only."""
    market = args.get("event_id")
    scenario = data["scenarios"][args.get("scenario", 0)]
    selected = next((r for r in rows if r["market"] == market), None) if market else next(iter(rows), None)
    if market and not selected:
        raise ValueError("event not in selected scenario")
    sid = scenario["scenario"]
    mode = data["evidence"]
    step = args.get("step_ms", 30000) * 1000000
    group = args.get("group", "all")

    def include(r):
        if group == "entered":
            return r["reason"] == "ESTIMATED"
        if group == "skipped":
            return r["reason"] != "ESTIMATED"
        if group == "unknown":
            return r["reason"] == "ESTIMATED" and r.get("settled_at") is None
        if group in ("won", "lost"):
            return r.get("won") == int(group == "won") and r.get("settled_at") is not None
        return group == "all"

    cohort = [r for r in rows if include(r)]
    refs = {r["market"]: r for r in cohort}
    if selected:
        refs[selected["market"]] = selected
    if len(rows) > MAX_ROWS or len({r["market"] for r in rows}) != len(rows):
        raise ValueError("ambiguous market identity")
    rules = lock["rules"]
    raw, status = source
    if raw and module.study_lock(rules, lock["input_sha256"]) != lock:
        raw, status = None, "METHOD_CHANGED"
    raw_rows = {}
    if raw:
        field = rules["columns"].get("market", "market")
        for row in json.loads(raw):
            key = str(row[field])
            if key in refs:
                if key in raw_rows:
                    raise ValueError("duplicate source market")
                raw_rows[key] = row
        if raw_rows.keys() != refs.keys():
            raise ValueError("incomplete source identity")
    paths, layers = [], []
    missing = 0
    for key, row in refs.items():
        origin = timestamp(row["signal_at"])
        slot = timestamp(row["slot"])
        side = row["side"]
        obs = [
            (slot + timestamp(t) - origin, num(mid) if side else 1 - num(mid))
            for t, mid in row["observations"]
        ]
        if any(t >= 0 for t, _ in obs):
            raise ValueError("non-causal signal reference")
        gaps, frames, invalid = [], [], 0
        if key in raw_rows:
            rec = module.normalize(raw_rows[key], rules, Counter())
            if (
                timestamp(rec["slot"]) != slot
                or rec["asset"] != row["asset"]
                or rec.get("condition") != row.get("condition")
                or rec.get("tokens", [None, None])[1 - side] != row.get("token")
            ):
                raise ValueError("source context does not match market")
            gaps = [(slot + timestamp(a) - origin, slot + timestamp(b) - origin) for a, b in rec["gaps"]]
            # Only the chosen side's own bid/ask. Never infer its book from the other side.
            cutoff, _ = module.quote_cutoff(rec, rules)
            limit = timestamp(cutoff) if cutoff is not None else None
            if mode == "TRADE_PROXY":
                for t, trades, ambiguous in rec["proxy_groups"][side]:
                    at = slot + timestamp(t)
                    if limit is not None and at >= limit:
                        break
                    if ambiguous:
                        invalid += len(trades)
                        gaps.append((at - origin, at - origin))
                        continue
                    for price, size, _ in trades:
                        if 0 < price < 1 and size > 0:
                            frames.append((at - origin, price))
            else:
                for f in rec["frames"]:
                    at = slot + timestamp(f[0])
                    if limit is not None and at >= limit:
                        break
                    bid, ask, size = f[1:4] if side else f[4:7]
                    if not bid or not ask or not 0 < bid < ask < 1 or size is None or size < 0:
                        invalid += 1
                        gaps.append((at - origin, at - origin))
                        continue
                    frames.append((at - origin, bid, ask, (bid + ask) / 2, size))
        if row is selected:
            if obs:
                layers.append(trace("SIGNAL_MID", "REFERENCE", obs))
            if frames:
                layers.append(
                    trace(
                        "PROXY" if mode == "TRADE_PROXY" else "OUTCOME",
                        "TRADE" if mode == "TRADE_PROXY" else "BOOK",
                        frames,
                        gaps,
                    )
                )
            missing = invalid
        if include(row):
            column = {"TRADE_PROXY": 1, "NEXT_BOOK": 2, "ARCHIVE_MID": 3}[mode]
            paths.append(([(p[0], p[column]) for p in frames], gaps, 1))
    graph = aligned(paths, step)
    graph.update(metric={"TRADE_PROXY": "PROXY", "NEXT_BOOK": "ASK", "ARCHIVE_MID": "MID"}[mode])
    related = [
        s for s in data["scenarios"] if all(s[k] == scenario[k] for k in ("anchors", "extra", "curve"))
    ]
    ids = {s["scenario"] for s in related}
    lookup = defaultdict(dict)
    for r in data["rows"]:
        if r["scenario"] in ids:
            lookup[r["scenario"]][r["market"]] = r
    paired = {r["market"] for r in cohort if "saving_vs_first" in r}
    variants = []
    for s in related:
        group_rows = lookup[s["scenario"]]
        if any(
            k not in group_rows
            or "saving_vs_first" not in group_rows[k]
            or any(
                group_rows[k][f] != refs[k][f] for f in ("slot", "side", "signal_at", "condition", "token")
            )
            for k in paired
        ):
            raise ValueError("paired signal mismatch")
        same = sum(group_rows[k]["sample"] == refs[k]["sample"] for k in paired)
        diff = sum(num(group_rows[k]["unit_cost"]) - num(refs[k]["unit_cost"]) for k in paired)
        x = group_rows.get(market or (selected or {}).get("market"))
        variants.append(
            dict(
                scenario=s["scenario"],
                delay=float(s["delay"]),
                paired=len(paired),
                same=same,
                delta=float(diff / len(paired)) if paired else None,
                sample=(
                    sec(timestamp(x["sample"]) - timestamp(x["signal_at"])) if x and "sample" in x else None
                ),
                price=x.get("price") if x else None,
                reason=x.get("reason") if x else None,
                quote_checks=x.get("quote_checks") if x else None,
            )
        )
    marks = []
    if selected:
        t = timestamp(selected["signal_at"])
        marks.append(mark("TARGET", timestamp(selected["target"]) - t))
        checks = selected.get("quote_checks") or []
        if checks and checks[0] in ("AMBIGUOUS_TRADE", "EXPIRED", "CLOSED", "OUTSIDE_HOLDOUT"):
            marks.append(mark(checks[0], timestamp(selected["resolution_at"]) - t))
        elif selected.get("sample") is not None:
            marks.append(
                mark(
                    "ESTIMATE" if selected["reason"] == "ESTIMATED" else "SKIPPED",
                    timestamp(selected["sample"]) - t,
                    selected.get("price"),
                )
            )
    timed = [sec(timestamp(r["sample"]) - timestamp(r["signal_at"])) for r in cohort if "sample" in r]
    common = sum(len({lookup[s["scenario"]][key]["sample"] for s in related}) == 1 for key in paired)
    return dict(
        same_sample=common,
        anchor="SIGNAL",
        scenario=sid,
        mode=mode,
        event_id=selected["market"] if selected else None,
        layers=layers,
        marks=marks,
        invalid=missing,
        status=status,
        aggregate=graph,
        execution=summary(cohort, timed),
        variants=variants,
        population=len(rows),
    )


def shared_series(rows, selected, sources, step, group, choice):
    """Project multiple orders against each series once. Never merge clocks or instruments."""
    sets = [r for r in rows if group == "all" or group in r["groups"]]
    layers, names, graph = [], [], None
    for name, kind, samples, gaps, continuous in sources:
        if not samples:
            continue
        times = [r[0] for r in samples]
        if times != sorted(times) or name in names:
            raise ValueError("ambiguous series")
        names.append(name)

        def window(t):
            start, stop = t - 6 * step, t + 6 * step
            aa, bb = bisect_left(times, start), bisect_left(times, stop)
            return (
                aa,
                bb,
                [(max(a, start) - t, min(b, stop) - t) for a, b in gaps if a < stop and b >= start],
            )

        if selected:
            t = selected["t"]
            a, b, holes = window(t)
            layers.append(trace(name, kind, [(ts - t, *v) for ts, *v in samples[a:b]], holes, continuous))
        if graph is not None or choice and choice != name:
            continue

        # Use the final eligible observation in each half-open bucket, without forward fill.
        def paths():
            for event in sets:
                t = event["t"]
                a, b, holes = window(t)
                values = []
                for i in range(-6, 6):
                    end = t + (i + 1) * step
                    k = bisect_left(times, end, a, b) - 1
                    if k >= a and times[k] >= end - step:
                        values.append((times[k] - t, samples[k][3 if kind == "BOOK" else 1]))
                yield values, holes, event.get("direction", 1)

        graph = aligned(paths(), step, kind in ("INDICATOR", "PROBABILITY"))
        graph.update(metric=name, kind=kind)
    if choice and graph is None:
        raise ValueError("series unavailable")
    times = [r["elapsed"] for r in sets if r.get("elapsed") is not None]
    return dict(
        layers=layers,
        sources=names,
        aggregate=graph,
        population=len(rows),
        execution=summary(sets, times),
        matched=len(sets),
    )


def field(product, ledger, task_id, name, cap):
    # Same principal and verified report index as the public result reader.
    page = product.call("read_backtest_result", dict(task_id=task_id, field=name, limit=cap), ledger)
    if "result" not in page:
        raise BridgeError("EVENT_FIELD_LIMIT", name)
    return page["result"]


def history(product, ledger, item, binding, quality, shift, start, stop):
    if quality.get("input_sha256") != item["sha256"] or quality.get("channel") != binding["channel"]:
        raise BridgeError("EVENT_BINDING_MISMATCH")
    points, gaps, offset, signature = [], [], 0, None
    complete = quality.get("status") == "COMPLETE"
    kind = "PRICE"
    for _ in range(10):
        # Deliberately bounded, via the existing double-checked dataset and Replay input.
        page = product.call(
            "read_market_history",
            dict(
                dataset_id=item["dataset_id"],
                expected_sha256=item["sha256"],
                start_ns=max(0, start - shift),
                end_ns=stop - shift,
                offset=offset,
                limit=100,
            ),
            ledger,
        )
        key = (page["source_digest"], page["quality"], page.get("archive_quality"), page["total_events"])
        if (
            signature is not None
            and signature != key
            or page.get("visibility_clock") != "available_at_ns"
            or page["dataset_id"] != item["dataset_id"]
            or not page["source_digest"]
        ):
            raise BridgeError("EVENT_SERIES_CHANGED")
        signature = key
        complete &= page["quality"].get("status") == "COMPLETE" and (
            (page.get("archive_quality") or {}).get("integrity") in (None, "COMPLETE")
        )
        for row in page["rows"]:
            t, p = row["available_at_ns"] + shift, row["payload"]
            if (
                not start <= t <= stop
                or row["channel"] != binding["channel"]
                or any(
                    row["binding"].get(k) != binding[k]
                    for k in (
                        "instrument",
                        "venue",
                        "product",
                        "channel",
                        "schema_version",
                        "authorized_scope",
                    )
                )
            ):
                raise BridgeError("EVENT_BINDING_MISMATCH")
            if row["continuity"] != "COMPLETE":
                complete = False
                if row["continuity"] == "GAP":
                    gaps.append((t, t))
                    continue
            if p["kind"] in ("QUOTE", "BOOK"):
                kind = "BOOK"
                if p["kind"] == "BOOK":
                    if not p.get("is_snapshot"):
                        raise BridgeError("EVENT_DELTA_REQUIRES_IMAGE")
                    bid = max((num(v["price"]) for v in p["bids"] if num(v["qty"]) > 0), default=None)
                    ask = min((num(v["price"]) for v in p["asks"] if num(v["qty"]) > 0), default=None)
                else:
                    bid = num(p["bid"]) if p.get("bid") else None
                    ask = num(p["ask"]) if p.get("ask") else None
                if bid and ask and 0 < bid < ask:
                    points.append((t, bid, ask, (bid + ask) / 2))
                else:
                    gaps.append((t, t))
            elif (
                p["kind"] in ("TRADE", "INDIVIDUAL_TRADE", "AGG_TRADE", "PERP_MARK", "PERP_INDEX")
                and num(p["price"]) > 0
            ):
                kind = "TRADE" if "TRADE" in p["kind"] else "PRICE"
                points.append(
                    (t, num(p["price"]), num(p["qty"])) if kind == "TRADE" else (t, num(p["price"]))
                )
            else:
                raise BridgeError("EVENT_UNSUPPORTED_CHANNEL")
        after = page["next_offset"]
        if after is None:
            continuous = complete and binding["channel"] == "QUOTE"
            return (binding["alias"], kind, points, gaps, continuous), complete
        if not page["rows"] or after != offset + len(page["rows"]):
            raise BridgeError("EVENT_CURSOR_INVALID")
        offset = after
    raise BridgeError("EVENT_HISTORY_LIMIT")


def native(product, args, ledger):
    task_id = args["task_id"]

    def identity():
        result = product.call("read_backtest_result", dict(task_id=task_id, limit=1), ledger)
        if result["sha256"] != args["report_sha256"]:
            raise BridgeError("EVENT_REPORT_CHANGED")
        return result["fields"]

    fields = identity()
    task = ledger.get_task(task_id)

    def read(k, cap=2**20):
        return field(product, ledger, task_id, k, cap) if k in fields else None

    orders = read("orders_log", 16 * 2**20) or []
    if len(orders) > MAX_ROWS or len({o["logical_order_id"] for o in orders}) != len(orders):
        raise ValueError("unsupported order count or identity")
    events, marks, warnings = [], [], []
    chosen = None
    for o in orders:
        t = o["created_at_ns"]
        if type(t) is not int or o["side"] not in ("BUY", "SELL"):
            raise ValueError("missing native clock or side")
        filled = num(o["filled_qty"]) > 0
        reason = o.get("venue_disposition") or o["state"]
        groups = (
            ["entered"]
            if filled
            else (
                ["skipped"]
                if o["state"] in ("CANCELLED", "CANCELED", "REJECTED", "EXPIRED")
                else ["unknown"]
            )
        )
        arrival = o.get("arrived_at_ns")
        entry = dict(
            t=t,
            reason=reason,
            groups=groups,
            direction=1 if o["side"] == "BUY" else -1,
            elapsed=sec(arrival - t) if arrival is not None else None,
        )
        events.append(entry)
        if o["logical_order_id"] == args["event_id"]:
            chosen = entry
            for k, label in (
                ("scheduled_arrival_ns", "TARGET"),
                ("arrived_at_ns", "ARRIVAL"),
                ("report_visible_at_ns", "VISIBLE"),
            ):
                if o.get(k) is not None:
                    marks.append(mark(label, o[k] - t))
    if not chosen:
        raise ValueError("order not present")
    selected_order = next(o for o in orders if o["logical_order_id"] == args["event_id"])
    try:
        fills = [
            f for f in (read("fills_log", 16 * 2**20) or []) if f["logical_order_id"] == args["event_id"]
        ]
        for f in fills[:8]:
            if f["instrument"] != selected_order["instrument"] or f["side"] != selected_order["side"]:
                raise BridgeError("EVENT_FILL_MISMATCH")
            marks.append(mark("FILL", f["at_ns"] - chosen["t"], f["price"]))
        if len(fills) > 8:
            warnings.append("FILL_LIMIT")
    except BridgeError as error:
        warnings.append(error.code)
    config = Path(task["config"])
    if config.stat().st_size > 4 * 1024**2:
        raise BridgeError("EVENT_CONFIG_LIMIT")
    raw = config.read_bytes()
    if hashlib.sha256(raw).hexdigest() != task["config_sha256"]:
        raise BridgeError("EVENT_CONFIG_CHANGED")
    config = json.loads(raw)
    sources = []
    step = args.get("step_ms", 1000) * 1000000
    bounds = read("logical_time") or {}
    shifts = {r["source"]: r["shift_ns"] for r in bounds.get("rebase", [])}
    quality = {x["alias"]: x for x in (read("data_quality") or {}).get("sources", [])}
    bindings = {x["alias"]: x for x in config.get("source_bindings", [])}
    dates = [o["t"] for o in events]
    start = max(bounds.get("first_available_at_ns") or 0, min(dates) - 6 * step)
    stop = min(bounds.get("last_available_at_ns") or max(dates) + 6 * step, max(dates) + 6 * step - 1)
    execution_sources = []
    for i, item in enumerate(config.get("research_input", [])):
        if i >= 8:
            warnings.append("SOURCE_LIMIT")
            break
        alias = item["alias"]
        binding = bindings.get(alias)
        if not binding or binding["channel"] not in EVENT_LAYERS:
            warnings.append("UNSUPPORTED_" + (binding["channel"] if binding else "SOURCE"))
            continue
        if len(sources) >= 4:
            warnings.append("SOURCE_LIMIT")
            break
        try:
            source, complete = history(
                product, ledger, item, binding, quality.get(alias, {}), shifts.get(alias, 0), start, stop
            )
            if not complete:
                warnings.append("PARTIAL")
            sources.append(source)
            if all(binding[k] == selected_order.get(k) for k in ("instrument", "venue", "product")):
                execution_sources.append(alias)
        except BridgeError as error:
            warnings.append(error.code)
    if "component_trace" in fields:
        try:
            values = defaultdict(list)
            for tick in read("component_trace", 8 * 2**20) or []:
                at = tick["logical_ns"]
                for row in tick["values"]:
                    v = row["value"]
                    if (
                        v["state"] == "READY"
                        and v.get("numeric") is not None
                        and type(v.get("available_at_ns")) is int
                        and v["available_at_ns"] <= at
                    ):
                        name = row["instance_id"] + " · " + v["unit"]
                        if name not in values and len(values) >= 6:
                            warnings.append("COMPONENT_LIMIT")
                            continue
                        values[name].append((at, num(v["numeric"])))
            sources.extend((k, "INDICATOR", v, [], False) for k, v in values.items())
        except BridgeError as exc:
            warnings.append(exc.code)
    result = shared_series(events, chosen, sources, step, args.get("group", "all"), args.get("series"))
    identity()
    for layer in result["layers"]:
        layer["execution"] = layer["name"] in execution_sources
    return dict(
        **result,
        task_id=task_id,
        report_sha256=args["report_sha256"],
        event_id=args["event_id"],
        anchor="ORDER",
        mode="REPLAY",
        marks=marks,
        status=" / ".join(dict.fromkeys(warnings)) or ("VERIFIED" if result["sources"] else "NO_SERIES"),
    )


def mapped_rows(raw, ref, mapping):
    """Read only an already registered attachment. Mappings cannot open paths or execute code."""
    text = raw.decode("utf-8-sig")
    suffix = Path(ref["id"]).suffix.lower()
    if suffix == ".csv":
        reader = csv.DictReader(io.StringIO(text, newline=""), strict=True)
        if not reader.fieldnames or len(set(reader.fieldnames)) != len(reader.fieldnames):
            raise ValueError("missing or repeated CSV headers")
        rows = reader
    elif suffix == ".jsonl":
        rows = (json.loads(line, parse_float=D) for line in io.StringIO(text) if line.strip())
    elif suffix == ".json":
        rows = json.loads(text, parse_float=D)
        if not isinstance(rows, list):
            raise ValueError("expected a JSON array")
    else:
        raise ValueError("chart mapping reads CSV, JSON arrays or JSONL only")
    scale = {"ns": 1, "us": 1000, "ms": 1000000, "s": NS}.get(mapping.get("time_unit"))
    if not scale or not isinstance(mapping.get("time"), str):
        raise ValueError("declare the availability column and time_unit (ns, us, ms or s)")
    samples = []
    try:
        for row in rows:
            if len(samples) >= 100000:
                raise ValueError("chart exceeds 100000 rows")
            if not isinstance(row, dict) or None in row:
                raise ValueError("expected named columns")
            t = num(row[mapping["time"]]) * scale
            if not 0 <= t <= 2**63 - 1 or t != int(t) or (samples and t < samples[-1][0]):
                raise ValueError("expected ordered integer availability nanoseconds after scaling")
            samples.append((int(t), row))
    except csv.Error as exc:
        raise ValueError("invalid CSV evidence") from exc
    return samples


def external_series(spec, rows):
    if rows is None:
        name, kind = spec["name"], spec["kind"]
        points = spec["points"]
    else:
        field = spec.get("field")
        name = spec.get("name", field)
        kind = spec["type"].upper()
        if kind == "NUMERIC":
            kind = "INDICATOR"
        if spec.get("unit"):
            name += " · " + spec["unit"]
    if not isinstance(name, str) or not 1 <= len(name) <= 120:
        raise ValueError("INVALID_NAME")
    if kind not in ("TRADE", "BOOK", "INDICATOR", "PRICE", "PROBABILITY"):
        raise ValueError("UNKNOWN_TYPE")
    if rows is not None:
        fields = (spec["bid"], spec["ask"]) if kind == "BOOK" else (field,)
        points = ((t, *(row[key] for key in fields)) for t, row in rows)
    gaps = spec.get("gaps", [])
    if (
        not isinstance(gaps, list)
        or len(gaps) > 128
        or any(type(a) != int or type(b) != int or b < a for a, b in gaps)
    ):
        raise ValueError("INVALID_GAP")
    samples = []
    for t, *values in points:
        if type(t) != int or not 0 <= t <= 2**63 - 1 or len(values) != (2 if kind == "BOOK" else 1):
            raise ValueError("INVALID_POINT")
        if samples and t < samples[-1][0]:
            raise ValueError("UNORDERED_TIME")
        if kind == "BOOK":
            bid, ask = map(num, values)
            if not 0 < bid < ask:
                raise ValueError("INVALID_BOOK")
            samples.append((t, bid, ask, (bid + ask) / 2))
        else:
            x = num(values[0])
            if (kind == "PROBABILITY" and not 0 <= x <= 1) or (kind in ("TRADE", "PRICE") and x <= 0):
                raise ValueError("INVALID_VALUE")
            samples.append((t, x))
    if not samples:
        raise ValueError("EMPTY")
    return name, kind, samples, gaps, False


def external(product, args, experiments):
    """Chart projection only. Neither registration nor ordinary report reads depend on it."""
    row = experiments.load(product, args["experiment_id"])
    root = product.data_root / "research-reports"
    mapping = args.get("mapping", row["parameters"].get("event_mapping"))
    if mapping is not None:
        i = mapping["evidence"]
        if type(i) != int or not 0 <= i < len(row["evidence"]):
            raise ValueError("select a registered evidence index")
        ref = row["evidence"][i]
    else:
        refs = [r for r in row["evidence"] if r["id"].endswith(".events.json")]
        if len(refs) != 1:
            raise ValueError("select one event file or provide a field mapping")
        ref = refs[0]
    if (
        experiments.verified(root, row["report"], True) != "VERIFIED"
        or experiments.verified(root, ref) != "VERIFIED"
    ):
        raise BridgeError("EVENT_EVIDENCE_UNVERIFIED")
    with (root / ref["id"]).open("rb") as f:
        raw = f.read(8 * 1024**2 + 1)
    if len(raw) > 8 * 1024**2 or hashlib.sha256(raw).hexdigest() != ref["sha256"]:
        raise BridgeError("EVENT_EVIDENCE_INVALID")
    if mapping is None:
        data = json.loads(raw, parse_float=D)
        if data["schema"] != "myrmeon-event-series/1" or data["clock"] != "available_at_ns":
            raise ValueError("invalid event series")
        rows = None
    else:
        data = mapping
        rows = mapped_rows(raw, ref, mapping)
    if not isinstance(data.get("events"), list) or not 1 <= len(data["events"]) <= MAX_ROWS:
        raise ValueError("specify one or more explicit event times in events[].at_ns")
    events = []
    neutral = all("side" not in e for e in data["events"])
    for e in data["events"]:
        side = e.get("side")
        status = e.get("status", "unknown")
        if (
            type(e["at_ns"]) != int
            or not 0 <= e["at_ns"] <= 2**63 - 1
            or (not neutral and side not in ("BUY", "SELL"))
            or status not in ("entered", "skipped", "unknown")
        ):
            raise ValueError("invalid event or mixed signed and unsigned events")
        groups = [status]
        if e.get("result") in ("won", "lost") and status == "entered":
            groups.append(e["result"])
        events.append(
            dict(t=e["at_ns"], reason=status, groups=groups, direction=-1 if side == "SELL" else 1)
        )
    if len({(e["t"], e["direction"]) for e in events}) != len(events):
        raise ValueError("duplicate event time and side")
    index = args.get("offset", 0)
    selected = events[index]
    if not isinstance(data["series"], list):
        raise ValueError("expected a list of series")
    series, omitted = [], []
    names = set()
    for j, spec in enumerate(data["series"][:8]):
        name = spec.get("name", spec.get("field")) if isinstance(spec, dict) else None
        name = name[:120] if isinstance(name, str) else f"#{j+1}"
        try:
            layer = external_series(spec, rows)
            if layer[0] in names:
                raise ValueError("DUPLICATE_NAME")
            names.add(layer[0])
            series.append(layer)
        except (ValueError, KeyError, TypeError, ArithmeticError, AttributeError, IndexError) as exc:
            # No partial numeric series. Bad columns are isolated from their siblings.
            reason = "MISSING_FIELD" if isinstance(exc, KeyError) else "INVALID_SERIES"
            if type(exc) is ValueError and str(exc).isupper() and len(str(exc)) < 32:
                reason = str(exc)
            omitted.append(dict(name=name, reason=reason))
    if len(data["series"]) > 8:
        omitted.append(dict(name=f"+{len(data['series'])-8}", reason="DISPLAY_LIMIT"))
    result = shared_series(
        events,
        selected,
        series,
        args.get("step_ms", 1000) * 1000000,
        args.get("group", "all"),
        args.get("series"),
    )
    if result["aggregate"] and neutral:
        result["aggregate"]["unsigned"] = True
    return dict(
        **result,
        experiment_id=row["experiment_id"],
        event_id=str(index),
        at_ns=str(selected["t"]),
        side=data["events"][index].get("side"),
        anchor="EVENT" if neutral else "SIGNAL",
        mode="EXTERNAL",
        marks=[],
        status="DECLARED",
        omitted=omitted,
        evidence_sha256=ref["sha256"],
        mapping_source=(
            "REQUEST" if "mapping" in args else "PARAMETERS" if mapping is not None else "EVENT_FILE"
        ),
    )
