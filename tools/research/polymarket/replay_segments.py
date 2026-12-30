"""Find independently replayable book intervals in a verified native Reader archive."""

from collections import Counter
from datetime import datetime, timezone
from decimal import Decimal
import hashlib
from pathlib import Path
import sys
import json


sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "ui"))
import raw_archive


WIRE = "myrmeon-raw-wire/1"
EVENT = "myrmeon-raw-market-event/1"
BOOK_CHANNELS = {"BOOK_SNAPSHOT", "BOOK_DELTA"}


def records(archive, report=None):
    yield from raw_archive.lines(archive, report)


def utc(ns):
    seconds, remainder = divmod(ns, 1_000_000_000)
    return datetime.fromtimestamp(seconds, tz=timezone.utc).strftime("%Y-%m-%dT%H:%M:%S") + f".{remainder:09d}Z"


def extend(span, row, time_ns):
    span["last_raw_seq"] = row["raw_seq"]
    if time_ns is None:
        return
    if "start_ns" not in span:
        span.update(start_ns=time_ns, start_utc=utc(time_ns))
    span.update(end_ns=time_ns, end_utc=utc(time_ns), duration_ns=time_ns - span["start_ns"])


class OutcomeConflict(ValueError):
    pass


def scan(archive, raw_report, depth, expected=None):
    segments, exclusions = [], []
    bids, asks = {}, {}
    seen = {}
    first = raw_report["first_seq"]
    if first is not None and (type(first) is not int or first < 1):
        raise ValueError("Invalid first raw sequence")
    count = 0
    active = None
    previous = previous_event = None
    claim_proved = False
    last_time = None
    excluded = None
    digest = hashlib.sha256()

    def exclude(reason, row, event=None):
        nonlocal active, excluded
        active = None
        if excluded is None or excluded["reason"] != reason:
            excluded = {"reason": reason, "first_raw_seq": row["raw_seq"], "channels": Counter()}
            exclusions.append(excluded)
        if event:
            excluded["channels"][event["channel"]] += 1
        extend(excluded, row, last_time)

    for line in records(archive, raw_report):
        if first is None:
            raise ValueError("Nonempty archive lacks an initial sequence")
        ordinal = first + count
        count += 1
        digest.update(line)
        row = json.loads(line)
        if type(row["raw_seq"]) is not int or row["raw_seq"] != ordinal or row["raw_session"] != raw_report["session"]:
            raise ValueError("Raw Reader sequence or session does not match its verified report")
        schema = row["schema"]
        if schema == WIRE:
            if expected is not None and "claim_sha256" in row:
                if (row["claim_sha256"] != expected["rules"] or row.get("asset_id") != expected["asset_id"]
                        or row.get("instrument") != expected["instrument"]):
                    raise OutcomeConflict("Raw wire market or outcome differs from native evidence")
                claim_proved = True
            continue
        if schema != EVENT:
            exclude("FEED_RECONNECTED" if schema == "myrmeon-raw-feed-reconnect/1" else "NON_MARKET_RECORD", row)
            bids.clear()
            asks.clear()
            previous = None
            continue
        event = row["event"]
        channel = event["channel"]
        if expected is not None:
            # Older Readers started with the claim digest in rules_version,
            # but tick changes replace it. Never infer labels from ticks alone.
            claim_proved |= event.get("rules_version") == expected["rules"]
            binding = event.get("binding", {})
            if (binding.get("venue") != "polymarket" or binding.get("product") != "PREDICTION_CLAIM"
                    or binding.get("instrument") != expected["instrument"]
                    or binding.get("channel") != channel
                    or event.get("provenance") != "polymarket-market:" + expected["condition"]
                    or not claim_proved or (event.get("rules_version") != expected["rules"]
                                            and not str(event.get("rules_version")).startswith("pm.tick:"))):
                raise OutcomeConflict("Archive binding differs from native outcome evidence")
        generation, sequence = event["source_generation"], event["source_sequence"]
        origin = (generation, event["rules_version"], event["provenance"])
        identity = (generation, channel, event["occurrence"])
        snapshot = channel == "BOOK_SNAPSHOT"
        at = event["available_at_ns"]
        reason = None
        if last_time is not None and at < last_time:
            raise ValueError("Reader archive availability clock moved backwards")
        last_time = at
        # Reader derives the event digest and logical ticks from local clocks
        # and sequence. Compare market content separately from that envelope.
        content = {k: v for k, v in event.items() if k not in
                   ("source_sequence", "received_at_ns", "available_at_ns", "digest", "logical_time")}
        content["timeline"] = event.get("logical_time", {}).get("timeline")
        fingerprint = hashlib.sha256(json.dumps(content, sort_keys=True).encode()).digest()
        repeated = identity in seen
        prior = seen.setdefault(identity, fingerprint)
        exact = previous_event == event and previous is not None
        if previous is not None and previous != (origin, sequence - 1):
            active = None
            if not snapshot:
                reason = "SOURCE_SEQUENCE_OR_RULES_CHANGED"
        previous = (origin, sequence)
        previous_event = event
        # Native projection checks every raw position. Removing even an exact
        # duplicate would invalidate this proof, so retain the boundary.
        if exact:
            reason = "EXACT_EVENT_RETRANSMISSION"
        elif repeated:
            reason = "EVENT_IDENTITY_CONFLICT" if prior != fingerprint else "REPEATED_EVENT_IDENTITY"
        continuity = event["continuity"]
        if continuity in {"GAP", "INVALID"} or (channel in BOOK_CHANNELS and continuity != "COMPLETE"):
            detail = event.get("continuity_reason") or continuity
            reason = detail.split(":", 1)[0] if detail.startswith("POLYMARKET_WS_DISCONNECTED") else detail
        if reason:
            exclude(reason, row, event)
            bids.clear()
            asks.clear()
            continue
        if active is None and not snapshot:
            exclude("WAITING_FOR_COMPLETE_SNAPSHOT", row, event)
            continue
        if snapshot:
            bids.clear()
            asks.clear()
        if channel in BOOK_CHANNELS:
            payload = event["payload"]
            for name, levels in (("bids", bids), ("asks", asks)):
                for level in payload[name]:
                    price = Decimal(level["price"])
                    if Decimal(level["qty"]):
                        levels[price] = level["qty"]
                    else:
                        levels.pop(price, None)
            if min(len(bids), len(asks)) < depth:
                exclude("BOOK_DEPTH_SHORTFALL", row, event)
                continue
            if max(bids) >= min(asks):
                exclude("LOCKED_OR_CROSSED_BOOK", row, event)
                continue
        if active is None:
            active = {"first_raw_seq": ordinal, "generation": generation, "channels": Counter(),
                      "trade_identity": Counter(), "feeds": {}}
            segments.append(active)
        excluded = None
        extend(active, row, at)
        active["channels"][channel] += 1
        if channel == "TRADE":
            active["trade_identity"]["verified" if continuity == "COMPLETE" else "unverified"] += 1
        active["feeds"].setdefault(channel, {key: event[key] for key in ("binding", "provenance", "rules_version")})

    value = digest.hexdigest()
    raw_archive.verify_receipt(raw_report, count, value)
    if not count:
        exclusions.append({"reason": "NO_DATA"})
    elif not segments and not exclusions:
        exclusions.append({"reason": "NO_MARKET_EVENTS"})
    return segments, exclusions, value


def stage(archive, segments, folder, expected_digest):
    """Write exact raw rows in each disjoint interval, checking source identity on this pass too."""
    digest = hashlib.sha256()
    pending = iter(segments)
    current = next(pending, None)
    stream = None
    try:
        for line in records(archive):
            digest.update(line)
            if current is None:
                continue
            seq = json.loads(line)["raw_seq"]
            if seq == current["first_raw_seq"]:
                stream = (folder / (current["id"] + ".jsonl")).open("xb")
            if stream is not None:
                stream.write(line)
            if seq == current["last_raw_seq"]:
                stream.close()
                stream = None
                current = next(pending, None)
        if current is not None or digest.hexdigest() != expected_digest:
            raise ValueError("Raw archive changed during segment extraction")
    finally:
        if stream is not None:
            stream.close()
