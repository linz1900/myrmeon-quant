"""Public Reader control for short-lived local clients. No account or service IPC.

Only a host-owned source file can supply a loopback peer or a Gamma binding.
One host per full subscription key owns the Reader pipe and optional recording.
"""
from __future__ import annotations

from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import queue
import re
import secrets
import stat
import subprocess
import sys
import threading
import time

_LIMIT = 32 << 20
_STALE = 5_000_000_000
_FLAGS = getattr(subprocess, "CREATE_NO_WINDOW", 0)
_ROUTE = ("source_id", "instrument", "channels", "depth")
_CONSUMER = re.compile("desktop|reader-[1-8]")
_HASH = re.compile("[a-f0-9]{64}")
_CAPTURE = re.compile("[a-f0-9]{32}")
_ACTIONS = ("CHECK", "SUBSCRIBE", "PAUSE", "RESUME", "STOP", "RECORD", "STOP_RECORD")
_REFERENCE = ("okx-spot", "okx-swap", "bybit-spot", "bybit-linear")


class SubscriptionError(ValueError):
    def __init__(self, code="PUBLIC_FEED_UNAVAILABLE"):
        super().__init__(code)
        self.code = code


def capabilities():
    """Upper bounds, intersected with installed native catalogs by the directory."""
    result = {p: dict(channels=["QUOTE", "TRADE"], depths=[1], transport=["WS"]) for p in _REFERENCE}
    for p in ("binance-spot", "binance-usdm-perp", "polymarket"):
        fields = ["DEPTH", "TRADE", "QUOTE"]
        if p == "binance-usdm-perp":
            fields += ["MARK", "INDEX", "FUNDING"]
        result[p] = dict(channels=fields, depths=[1, 5, 10, 20], max_depth=20,
                         transport=["WS"] if p == "polymarket" else ["WS", "REST"])
    return result


def _route(row):
    source, symbol, fields, depth = (row[k] for k in _ROUTE)
    bad = SubscriptionError("PARAMS_INVALID")
    if not isinstance(source, str) or not isinstance(symbol, str):
        raise bad
    kind, _, protocol = source.partition(":")
    cap = capabilities().get(protocol)
    if (not cap or kind != ("reference" if protocol in _REFERENCE else "adapter")
            or type(depth) is not int or not 1 <= depth <= cap.get("max_depth", 1)
            or type(fields) is not list or not 1 <= len(fields) <= 6
            or not all(f in cap["channels"] for f in fields) or len(set(fields)) != len(fields)):
        raise bad
    if protocol == "polymarket":
        valid = re.fullmatch(r"pm\.[a-f0-9]{64}", symbol)
    elif protocol.startswith("okx"):
        valid = (len(symbol) <= 48 and re.fullmatch("[A-Z0-9]+-[A-Z0-9]+(-SWAP)?", symbol)
                 and symbol.endswith("-SWAP") == (protocol == "okx-swap"))
    else:
        valid = re.fullmatch("[A-Z0-9]{2,40}", symbol)
    if not valid:
        raise SubscriptionError("INSTRUMENT_INVALID")
    return dict(source_id=source, instrument=symbol, channels=sorted(fields), depth=depth)


def _bytes(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()


def _digest(value):
    return hashlib.sha256(_bytes(value)).hexdigest()


def _plain(path, directory=False):
    info = path.lstat()
    check = stat.S_ISDIR if directory else stat.S_ISREG
    if not check(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise SubscriptionError()
    return info


def _read(path, limit=1 << 20):
    info = _plain(path)
    if info.st_size > limit:
        raise SubscriptionError()
    with path.open("rb") as f:
        if not os.path.samestat(info, os.fstat(f.fileno())):
            raise SubscriptionError()
        return json.loads(f.read(limit + 1))


def _save(path, value):
    temp = path.with_suffix("." + secrets.token_hex(8))
    with temp.open("xb") as f:
        f.write(_bytes(value))
    try:
        for attempt in range(6):
            try:
                os.replace(temp, path)
                return
            except PermissionError:
                if attempt == 5:
                    raise
                time.sleep(.01)
    finally:
        temp.unlink(missing_ok=True)


def _source(root, protocol):
    """An explicit configuration is an allowlist. Never fall back on a miss."""
    path = root / "markets" / "public-sources.json"
    config = {}
    try:
        path.lstat()
    except FileNotFoundError:
        pass
    else:
        _plain(path.parent, True)
        try:
            config = _read(path)[protocol]
        except (KeyError, TypeError, ValueError):
            raise SubscriptionError("PUBLIC_SOURCE_UNAVAILABLE") from None
        if (type(config) is not dict or not set(config) <= {"loopback", "official", "markets"}
                or ("loopback" in config) == (config.get("official") is True)):
            raise SubscriptionError("PUBLIC_SOURCE_UNAVAILABLE")
    if "loopback" in config:
        peer = config["loopback"]
        if not (isinstance(peer, str) and re.fullmatch(r"(127\.0\.0\.1|\[::1\]):[1-9][0-9]{0,4}", peer)
                and int(peer.rsplit(":", 1)[1]) <= 65535):
            raise SubscriptionError("PUBLIC_SOURCE_UNAVAILABLE")
    if type(config.get("markets", {})) is not dict:
        raise SubscriptionError("PUBLIC_SOURCE_UNAVAILABLE")
    return config


def _binding(root, route, config=None):
    protocol = route["source_id"].split(":")[1]
    if config is None:
        config = _source(root, protocol)
    spec = dict(route)
    if "loopback" in config:
        spec.update(loopback=config["loopback"])
    if protocol == "polymarket":
        market = config.get("markets", {}).get(route["instrument"])
        if not isinstance(market, dict):
            raise SubscriptionError("GAMMA_BINDING_REQUIRED")
        keys = ("id", "version", "conditionId", "outcomes", "positionIds", "clobTokenIds", "negRisk")
        spec.update(market={k:market[k] for k in keys if k in market})
    if len(_bytes(spec)) > 65535:
        raise SubscriptionError("PUBLIC_SOURCE_UNAVAILABLE")
    return spec


def _verified_claims(program, markets):
    """One offline Reader batch. Each configured ID must match its own Gamma row."""
    if not markets:
        return {}
    result = subprocess.run([_binary(program), "--polymarket-claims"],
                            input=_bytes(list(markets.values())), capture_output=True,
                            timeout=5, creationflags=_FLAGS)
    if result.returncode or len(result.stdout) > 16 << 20:
        raise SubscriptionError("PUBLIC_SOURCE_UNAVAILABLE")
    reports = json.loads(result.stdout)
    if not isinstance(reports, list) or len(reports) != len(markets):
        raise SubscriptionError("PUBLIC_SOURCE_UNAVAILABLE")
    verified = {}
    for (instrument, market), report in zip(markets.items(), reports):
        if (not isinstance(report, dict) or report.get("mapping") != "RESOLVED"
                or any(report.get(k) != market.get(k) for k in ("id", "conditionId", "version"))
                or not isinstance(report.get("outcomes"), list)):
            continue
        # Never use the position of a claim in the outcomes array as its identity.
        names = [r.get("name") for r in report["outcomes"] if isinstance(r, dict)
                 and r.get("instrument") == instrument]
        if len(names) == 1 and isinstance(names[0], str) and names[0].strip():
            verified[instrument] = names[0]
    return verified


def prediction_instruments(program, root):
    """Return only public labels and IDs. No profile, credentials or network."""
    try:
        config = _source(root, "polymarket")
    except SubscriptionError as exc:
        if exc.code == "PUBLIC_SOURCE_UNAVAILABLE":
            return []
        raise
    entries = config.get("markets", {})
    markets = {}
    for instrument in sorted(entries):
        try:
            route = _route(dict(source_id="adapter:polymarket", instrument=instrument,
                                channels=["QUOTE"], depth=1))
            markets[instrument] = _binding(root, route, config)["market"]
        except (SubscriptionError, ValueError):
            continue
    choices = []
    for instrument, name in _verified_claims(program, markets).items():
        question = entries[instrument].get("question")
        choices.append(dict(instrument=instrument, outcome=name,
                            question=question.strip() if isinstance(question, str) and question.strip() else None))
    return choices


@contextmanager
def _lock(path, wait):
    """A per-subscription lock released by the OS on process loss."""
    try:
        _plain(path)
    except FileNotFoundError:
        pass
    with path.open("a+b") as handle:
        deadline = time.monotonic() + wait
        while True:
            try:
                if os.name == "nt":
                    import msvcrt
                    handle.seek(0)
                    msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
                else:
                    import fcntl
                    fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except OSError:
                if time.monotonic() >= deadline:
                    yield False
                    return
                time.sleep(.03)
        yield True


def _alive(lane):
    with _lock(lane / "host.lock", 0) as free:
        return not free


def _empty(route):
    return dict(route, phase="STOPPED", consumers=0, attached=[], paused=[], gaps=0, events=0,
                reconnects=0, last_received_at_ns=None, error=None, latest=None, recording=False,
                recorded_events=0, recorded_bytes=0, limit_bytes=_LIMIT, capture_id=None,
                host_pid=None, reader_pid=None)


def _running(row):
    return row["recording"] or bool(set(row["attached"]) - set(row["paused"]))


def _status(lane):
    row = _read(lane / "state.json")
    route = _route(row)
    if (not _HASH.fullmatch(lane.name) or row["key"] != lane.name
            or row["environment"] not in ("PUBLIC", "LOOPBACK")
            or row["phase"] not in ("STARTING", "RECEIVING", "STALE", "GAP", "RECONNECTING",
                                    "ERROR", "PAUSED", "STOPPED")
            or row["error"] not in (None, "PUBLIC_HOST_LOST", "PUBLIC_STREAM_INTERRUPTED",
                                    "CAPTURE_WRITE_FAILED", "CAPTURE_LIMIT")
            or type(row["recording"]) is not bool
            or row["capture_id"] is not None and not _CAPTURE.fullmatch(row["capture_id"])
            or not all(type(row[k]) is int and row[k] >= 0 for k in (
                "consumers", "events", "gaps", "reconnects", "recorded_events", "recorded_bytes", "limit_bytes"))
            or row["last_received_at_ns"] is not None and type(row["last_received_at_ns"]) is not int
            or not all(_CONSUMER.fullmatch(x) for x in row["attached"] + row["paused"])
            or not set(row["paused"]) <= set(row["attached"])):
        raise SubscriptionError()
    if _running(row) and not 0 <= time.time_ns() - row["heartbeat"] < _STALE:
        row.update(phase="ERROR", error="PUBLIC_HOST_LOST", reader_pid=None, host_pid=None,
                   recording=False)
    return {k:row[k] for k in _empty(route)} | {"key":lane.name, "environment":row["environment"]}


def _lanes(root):
    base = root / "public-feeds"
    if base.exists():
        _plain(base, True)
        for lane in base.iterdir():
            if _HASH.fullmatch(lane.name):
                _plain(lane, True)
                yield lane


def snapshot(data_root):
    """Read-only. No process, account, lock, network access or new files."""
    states = []
    for lane in _lanes(Path(data_root).resolve()):
        try:
            states.append(_status(lane))
        except (OSError, ValueError, TypeError, KeyError):
            continue
    return states


def _capture_file(path):
    """No linked archive member, including a second hard link, may be managed."""
    info = _plain(path)
    if info.st_nlink != 1:
        raise SubscriptionError("CAPTURE_UNAVAILABLE")
    return info


def _capture_meta(path):
    _capture_file(path)
    row = _read(path)
    if (row["capture_id"] != path.stem or row["key"] != path.parent.name
            or row["environment"] not in ("LOOPBACK", "PUBLIC") or type(row["recording"]) is not bool
            or any(type(row[k]) is not int or row[k] < 0 for k in ("gaps", "events", "limit_bytes", "recorded_bytes"))
            or any(row[k] is not None and type(row[k]) is not int for k in ("start_ns", "end_ns"))):
        raise SubscriptionError("CAPTURE_CHANGED")
    # A single atomic sidecar controls visibility. Keep the original Reader
    # receipt and event bytes untouched, including across trash / restore cycles.
    marker = path.with_suffix(".lifecycle")
    try:
        _capture_file(marker)
    except FileNotFoundError:
        state = None
    else:
        state = _read(marker, 1024)
        if (not isinstance(state, dict) or set(state) != {"archive", "generation", "trashed"}
                or type(state["trashed"]) is not bool or not _CAPTURE.fullmatch(state["generation"])
                or state["archive"] != _digest(row)):
            raise SubscriptionError("CAPTURE_CHANGED")
    revision = _digest(["public-capture/1", row, state])
    return row, bool(state and state["trashed"]), revision


def _check_seal(path, row):
    data = path.with_suffix(".jsonl")
    before = _capture_file(data)
    if not 0 <= before.st_size == row["recorded_bytes"] <= _LIMIT:
        raise SubscriptionError("CAPTURE_CHANGED")
    with data.open("rb") as stream:
        if not os.path.samestat(before, os.fstat(stream.fileno())):
            raise SubscriptionError("CAPTURE_CHANGED")
        actual = hashlib.file_digest(stream, "sha256").hexdigest()
    after = _capture_file(data)
    if (not os.path.samestat(before, after) or before.st_mtime_ns != after.st_mtime_ns
            or before.st_size != after.st_size
            or _digest([{k:v for k,v in row.items() if k != "seal"}, actual]) != row.get("seal")):
        raise SubscriptionError("CAPTURE_CHANGED")


def _captures(data_root, trashed):
    """Check the newest closed sessions first under a bounded local read budget."""
    records, candidates = [], []
    remaining = 64 << 20
    for lane in _lanes(Path(data_root).resolve()):
        for path in lane.glob("*.capture"):
            try:
                candidates.append((_capture_file(path).st_mtime_ns, path))
            except (OSError, SubscriptionError):
                continue
    for _, path in sorted(candidates, reverse=True):
        if not _CAPTURE.fullmatch(path.stem):
            continue
        try:
            row, hidden, revision = _capture_meta(path)
            if hidden != trashed:
                continue
            route = _route(row)
            integrity = "UNKNOWN"
            if row["recording"]:
                row["recording"] = time.time_ns() - row["heartbeat"] < _STALE
            else:
                integrity = "INVALID"
                try:
                    if _capture_file(path.with_suffix(".jsonl")).st_size == row["recorded_bytes"] <= _LIMIT:
                        if row["recorded_bytes"] > remaining:
                            integrity = "UNKNOWN"
                        else:
                            remaining -= row["recorded_bytes"]
                            _check_seal(path, row)
                            integrity = "VERIFIED"
                except (OSError, SubscriptionError):
                    pass
            records.append(dict(route, integrity=integrity, revision=revision, trashed=hidden, **{k:row[k] for k in (
                "key","gaps","capture_id","events","recorded_bytes","limit_bytes","recording",
                "start_ns","end_ns","environment")}))
        except (OSError, KeyError, TypeError, ValueError, RecursionError):
            continue
    return records


def captures(data_root):
    return _captures(data_root, False)


def capture_trash(data_root):
    return _captures(data_root, True)


def _check_capture_lane(root, lane):
    for folder in (root, lane.parent, lane):
        _plain(folder, True)
        if folder.resolve(strict=True) != folder:
            raise SubscriptionError("CAPTURE_UNAVAILABLE")


def _capture_idle(lane, row):
    # Check the raw state, not the status projection which can mark a stale
    # host offline. Another capture or an attached observer may remain active.
    for name in ("binding.json", "state.json", "control.json"):
        _capture_file(lane / name)
    binding = _read(lane / "binding.json")
    state = _read(lane / "state.json")
    pending = _read(lane / "control.json")
    if (_digest(["PUBLIC", binding]) != lane.name or _route(binding) != _route(row)
            or ("LOOPBACK" if "loopback" in binding else "PUBLIC") != row["environment"]
            or state["key"] != lane.name or type(state["recording"]) is not bool
            or state["recording"] and not _CAPTURE.fullmatch(state["capture_id"])
            or pending["capture"] is not None and not _CAPTURE.fullmatch(pending["capture"])):
        raise SubscriptionError("CAPTURE_UNAVAILABLE")
    if (row["recording"] or pending["capture"] == row["capture_id"]
            or state["recording"] and state["capture_id"] == row["capture_id"]):
        raise SubscriptionError("CAPTURE_BUSY")


def capture_manage(data_root, request):
    """Manage one finalized public capture using the same stream lock as RECORD."""
    try:
        if (type(request) is not dict or set(request) != {"action", "key", "capture_id", "revision"}
                or not all(type(v) is str for v in request.values())
                or request["action"] not in ("TRASH", "RESTORE", "PURGE")
                or not _HASH.fullmatch(request["key"]) or not _CAPTURE.fullmatch(request["capture_id"])
                or not _HASH.fullmatch(request["revision"])):
            raise SubscriptionError("CAPTURE_UNAVAILABLE")
        root = Path(data_root)
        lane = root / "public-feeds" / request["key"]
        path = lane / (request["capture_id"] + ".capture")
        marker = path.with_suffix(".lifecycle")
        _check_capture_lane(root, lane)
        lock = lane / "commands.lock"
        _capture_file(lock)
        with _lock(lock, 3) as acquired:
            if not acquired:
                raise SubscriptionError("CAPTURE_BUSY")
            _check_capture_lane(root, lane)
            row, trashed, revision = _capture_meta(path)
            action = request["action"]
            if revision != request["revision"] or trashed != (action != "TRASH"):
                raise SubscriptionError("CAPTURE_CHANGED")
            _capture_idle(lane, row)
            # The overview has a hashing budget. Always verify this exact
            # archive independently, even if its earlier integrity was unknown.
            _check_seal(path, row)
            _check_capture_lane(root, lane)
            if _capture_meta(path)[2] != revision:
                raise SubscriptionError("CAPTURE_CHANGED")
            _capture_idle(lane, row)
            if action == "PURGE":
                # Never enumerate for deletion or remove the lane. Other sessions,
                # observers and request receipts may still depend on it.
                members = (path.with_suffix(".jsonl"), path, marker)
                for member in members:
                    _capture_file(member)
                for member in members:
                    member.unlink()
            else:
                _save(marker, dict(archive=_digest(row), generation=secrets.token_hex(16),
                                   trashed=action == "TRASH"))
            return {"ok": True}
    except FileNotFoundError:
        raise SubscriptionError("CAPTURE_CHANGED") from None
    except SubscriptionError as exc:
        if exc.code in ("CAPTURE_CHANGED", "CAPTURE_BUSY", "CAPTURE_UNAVAILABLE"):
            raise
        raise SubscriptionError("CAPTURE_UNAVAILABLE") from None
    except (OSError, ValueError, TypeError, KeyError, AttributeError, RecursionError, RuntimeError):
        raise SubscriptionError("CAPTURE_UNAVAILABLE") from None


def resolve(data_root, route):
    """Resolve a selection locally without opening a feed or exposing endpoints."""
    try:
        spec = _binding(Path(data_root).resolve(), _route(route))
        return dict(key=_digest(["PUBLIC", spec]), environment="LOOPBACK" if "loopback" in spec else "PUBLIC")
    except SubscriptionError:
        raise
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        raise SubscriptionError() from None


def command(program_root, data_root, request, *, before_action=None):
    try:
        keys = {*_ROUTE, "action", "consumer"}
        if (not isinstance(request, dict) or set(request) not in (keys, keys | {"expected_capture_id"})
                or "expected_capture_id" in request and (
                    request["action"] != "STOP_RECORD" or type(request["expected_capture_id"]) is not str
                    or not _CAPTURE.fullmatch(request["expected_capture_id"]))
                or request["action"] not in _ACTIONS or type(request["consumer"]) is not str
                or not _CONSUMER.fullmatch(request["consumer"])):
            raise SubscriptionError("PARAMS_INVALID")
        return _command(Path(program_root).resolve(), Path(data_root).resolve(), _route(request),
                        request["action"], request["consumer"], request.get("expected_capture_id"), before_action)
    except SubscriptionError:
        raise
    except (OSError, ValueError, KeyError, TypeError, AttributeError, subprocess.SubprocessError):
        raise SubscriptionError() from None


def _effective(route):
    return route if "DEPTH" in route["channels"] else dict(route, depth=1)


def _command(program, root, route, action, consumer, expected_capture_id=None, before_action=None):
    base = root / "public-feeds"
    closing = action in ("STOP", "STOP_RECORD", "PAUSE")
    if closing:
        # Ending an existing observation does not need a working source or binary.
        rows = snapshot(root)
        if action == "STOP_RECORD":
            matches = [row for row in rows if row["recording"] and _effective(_route(row)) == _effective(route)
                       and (expected_capture_id is None or row["capture_id"] == expected_capture_id)]
            if len(matches) > 1 and expected_capture_id is None:
                matches = [row for row in matches if _route(row) == route]
            if len(matches) > 1 or (not matches and expected_capture_id is not None):
                raise SubscriptionError("CAPTURE_CHANGED")
        else:
            matches = [row for row in rows if _route(row) == route and consumer in row["attached"]]
        if not matches:
            return next((row for row in rows if _route(row) == route), _empty(route))
        key = matches[0]["key"]
        route = _route(matches[0])
    else:
        rows = snapshot(root)
        if action in ("RECORD", "CHECK") and "DEPTH" not in route["channels"]:
            # Existing captures can predate depth normalization. Keep their lane and IDs.
            same = [row for row in rows if _effective(_route(row)) == _effective(route)]
            existing = [_route(row) for row in same if row["recording"]]
            if len(existing) > 1:
                raise SubscriptionError("PUBLIC_FEED_BUSY")
            # Prefer a shared observer over opening another upstream for a legacy
            # non-book depth. Use a deterministic lane if several observers exist.
            observers = [_route(row) for row in same if row["attached"]]
            route = existing[0] if existing else min(observers, key=lambda r: r["depth"],
                                                     default=_effective(route))
        spec = _binding(root, route)
        if "market" in spec and not _verified_claims(program, {route["instrument"]: spec["market"]}):
            raise SubscriptionError("GAMMA_BINDING_REQUIRED")
        key = _digest(["PUBLIC", spec])
        base.mkdir(parents=True, exist_ok=True)
        _plain(base, True)
        # Changing a route must not leave a hidden old consumer or recorder.
        if any(_route(s) == route and s["key"] != key and (s["attached"] or s["recording"])
               for s in rows):
            raise SubscriptionError("PUBLIC_SOURCE_CHANGED")
    lane = base / key
    lane.mkdir(exist_ok=True)
    _plain(lane, True)
    with _lock(lane / "commands.lock", 10) as acquired:
        if not acquired:
            raise SubscriptionError("PUBLIC_FEED_BUSY")
        old = _status(lane) if (lane / "state.json").exists() else _empty(route)
        active = _alive(lane)
        if expected_capture_id is not None:
            # A replacement may have started after the snapshot, or its control may
            # still be awaiting acknowledgement after an earlier caller timed out.
            if not active or not old["recording"] or old["capture_id"] != expected_capture_id or _route(old) != route:
                raise SubscriptionError("CAPTURE_CHANGED")
            pending = _read(lane / "control.json")
            if pending.get("capture") != expected_capture_id:
                raise SubscriptionError("CAPTURE_CHANGED")
            if any(pending.get(k) != old[k] for k in ("attached", "paused")):
                raise SubscriptionError("PUBLIC_FEED_BUSY")
        if action == "CHECK":
            if before_action is not None and not before_action(old, None):
                raise SubscriptionError("PERMISSION_DENIED")
            if active:
                if old["phase"] == "RECEIVING":
                    return dict(old, phase="CHECKED")
                raise SubscriptionError("PUBLIC_FEED_NOT_RECEIVING")
            return _check(program, route, spec)
        attached, paused = set(old["attached"]), set(old["paused"])
        capture = old["capture_id"] if old["recording"] else None
        if action == "SUBSCRIBE":
            attached.add(consumer)
            paused.discard(consumer)
        elif action == "RESUME":
            if consumer not in attached:
                raise SubscriptionError("NOT_SUBSCRIBED")
            paused.discard(consumer)
        elif action == "PAUSE":
            paused.add(consumer)
        elif action == "STOP":
            attached.discard(consumer)
            paused.discard(consumer)
        elif action == "RECORD":
            capture = capture or secrets.token_hex(16)
        else:
            capture = None
        if before_action is not None:
            # Only trusted host code can supply this hook. Pin the exact intent
            # before sending it and recheck access while holding the lane lock.
            if action == "RECORD":
                if active:
                    pending = _read(lane / "control.json")
                    if pending["capture"] != (old["capture_id"] if old["recording"] else None) or any(
                            pending[k] != old[k] for k in ("attached", "paused")):
                        raise SubscriptionError("PUBLIC_FEED_BUSY")
                elif old["recording"]:
                    raise SubscriptionError("PUBLIC_FEED_BUSY")
            if not before_action(old, capture):
                raise SubscriptionError("PERMISSION_DENIED")
            if action == "RECORD" and old["recording"]:
                return old
        nonce = secrets.token_hex(16)
        control = dict(attached=sorted(attached), paused=sorted(paused), capture=capture, nonce=nonce)
        running = bool(attached - paused or capture)
        if not active and (closing or not running):
            old.update(attached=sorted(attached), paused=sorted(paused), consumers=len(attached),
                       recording=False, reader_pid=None, host_pid=None, heartbeat=time.time_ns(),
                       phase="ERROR" if running else "PAUSED" if attached else "STOPPED")
            _save(lane / "state.json", old)
            return old
        _save(lane / "control.json", control)
        process = None
        if not active:
            _binary(program)
            _save(lane / "binding.json", spec)
            process = subprocess.Popen([sys.executable, "-I", "-X", "utf8", "-B", str(Path(__file__).resolve()),
                                        str(program), str(lane)], stdin=subprocess.DEVNULL,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                       creationflags=_FLAGS, start_new_session=os.name != "nt")
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            try:
                current = _read(lane / "state.json")
                if current.get("ack") == nonce and (running or not _alive(lane)):
                    return _status(lane)
            except FileNotFoundError:
                pass
            if process and process.poll() is not None:
                break
            time.sleep(.03)
        raise SubscriptionError("PUBLIC_HOST_UNAVAILABLE")


def _binary(program):
    path = program / "bin" / ("myrmeon-reader.exe" if os.name == "nt" else "myrmeon-reader")
    _plain(path)
    if path.resolve() != path:
        raise SubscriptionError()
    return path


@contextmanager
def _reader(program, spec):
    """Closing the only write end of stdin also stops a blocked Reader."""
    binary = _binary(program)
    pipe = subprocess.Popen([binary, "--public-stream"], stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, creationflags=_FLAGS)
    events = queue.Queue(512)
    stop = threading.Event()

    def receive():
        try:
            for line in pipe.stdout:
                if len(line) > 65536:
                    break
                row = json.loads(line)
                while not stop.is_set():
                    try:
                        events.put(row, timeout=.1)
                        break
                    except queue.Full:
                        continue
                if stop.is_set():
                    return
        finally:
            while not stop.is_set():
                try:
                    events.put(None, timeout=.1)
                    break
                except queue.Full:
                    continue

    try:
        pipe.stdin.write(_bytes(spec) + b"\n")
        pipe.stdin.flush()
        threading.Thread(target=receive, daemon=True).start()
        yield pipe.pid, events
    finally:
        stop.set()
        try:
            pipe.stdin.close()
        except OSError:
            pass
        try:
            pipe.wait(timeout=1)
        except subprocess.TimeoutExpired:
            pipe.kill()
            pipe.wait()
        pipe.stdout.close()


def _check(program, route, spec):
    with _reader(program, spec) as (pid, events):
        try:
            row = events.get(timeout=6)
        except queue.Empty:
            raise SubscriptionError("PUBLIC_CHECK_TIMEOUT") from None
        if not row or row.get("channel") not in route["channels"]:
            raise SubscriptionError("PUBLIC_CHECK_FAILED")
        status = _empty(route)
        status.update(phase="CHECKED", latest=row, events=1, last_received_at_ns=row["received_at_ns"],
                      environment="LOOPBACK" if "loopback" in spec else "PUBLIC")
        return status


class _Recording:
    def __init__(self, lane, status, capture):
        if not _CAPTURE.fullmatch(capture):
            raise SubscriptionError()
        self.path = lane / (capture + ".capture")
        self.data = self.path.with_suffix(".jsonl").open("xb")
        self.digest = hashlib.sha256()
        self.meta = dict(_route(status), capture_id=capture, key=lane.name, recording=True,
                         environment=status["environment"], limit_bytes=_LIMIT, gaps=0, events=0,
                         recorded_bytes=0, start_ns=None, end_ns=None)
        status.update(capture_id=capture, recording=True, recorded_bytes=0, recorded_events=0)

    def append(self, row, status):
        data = _bytes(row) + b"\n"
        meta = self.meta
        if meta["recorded_bytes"] + len(data) > _LIMIT:
            raise SubscriptionError("CAPTURE_LIMIT")
        self.data.write(data)
        self.digest.update(data)
        meta["recorded_bytes"] += len(data)
        if "gap" in row:
            meta["gaps"] += 1
        else:
            meta["events"] += 1
            meta["end_ns"] = row["received_at_ns"]
            if meta["start_ns"] is None:
                meta["start_ns"] = meta["end_ns"]
        status.update(recorded_bytes=meta["recorded_bytes"], recorded_events=meta["events"])

    def publish(self, finish=False):
        self.meta.update(heartbeat=time.time_ns())
        try:
            self.data.flush()
            if finish:
                os.fsync(self.data.fileno())
                self.meta.update(recording=False)
                self.meta.update(seal=_digest([self.meta, self.digest.hexdigest()]))
            _save(self.path, self.meta)
        finally:
            if finish:
                self.data.close()


class _Host:
    def __init__(self, program, lane):
        self.program, self.lane = program, lane
        self.spec = _read(lane / "binding.json")
        if _digest(["PUBLIC", self.spec]) != lane.name:
            raise SubscriptionError()
        self.status = _empty(_route(self.spec))
        self.status.update(key=lane.name, environment="LOOPBACK" if "loopback" in self.spec else "PUBLIC",
                           host_pid=os.getpid(), phase="STARTING", ack=None)
        self.record = None
        self.record_error = None
        self.next_control = self.next_publish = 0
        self.broken = set()
        self.times = {}
        self.started = time.monotonic()
        self.failures = 0

    def _finish(self):
        if self.record:
            try:
                self.record.publish(finish=True)
            except OSError:
                self.record_error = "CAPTURE_WRITE_FAILED"
            self.record = None
        self.status.update(recording=False)

    def _publish(self):
        if self.record:
            try:
                self.record.publish()
            except OSError:
                self.record_error = "CAPTURE_WRITE_FAILED"
                self._finish()
        state = self.status
        if self.record_error:
            state["error"] = self.record_error
        state["heartbeat"] = time.time_ns()
        _save(self.lane / "state.json", state)
        self.next_publish = time.monotonic() + .2

    def _poll(self):
        now = time.monotonic()
        state = self.status
        if now >= self.next_control:
            ctrl = _read(self.lane / "control.json")
            self.next_control = now + .05
            if state["ack"] != ctrl["nonce"]:
                state.update(ack=ctrl["nonce"], attached=ctrl["attached"], paused=ctrl["paused"],
                             consumers=len(ctrl["attached"]))
                if not ctrl["capture"] or ctrl["capture"] != state["capture_id"]:
                    self._finish()
                    if ctrl["capture"]:
                        self.record_error = None
                        try:
                            self.record = _Recording(self.lane, state, ctrl["capture"])
                            if self.broken:
                                self._append(dict(gap="OPEN", received_at_ns=time.time_ns()))
                        except OSError:
                            self.record_error = "CAPTURE_WRITE_FAILED"
                self.next_publish = 0
        if not _running(state):
            return False
        if now >= self.next_publish:
            if state["phase"] in ("STARTING", "RECEIVING", "STALE"):
                if self.broken:
                    state["phase"] = "GAP"
                elif self.times and min(self.times.values()) < time.time_ns() - _STALE:
                    state["phase"] = "STALE"
                elif len(self.times) == len(state["channels"]):
                    state["phase"] = "RECEIVING"
                else:
                    state["phase"] = "STALE" if now - self.started > _STALE / 1e9 else "STARTING"
            self._publish()
        return True

    def _append(self, row):
        if self.record:
            try:
                self.record.append(dict(row, generation=self.status["reconnects"] + 1), self.status)
            except (SubscriptionError, OSError) as exc:
                self.record_error = getattr(exc, "code", "CAPTURE_WRITE_FAILED")
                self._finish()
                self.next_publish = 0

    def _observe(self, row):
        state = self.status
        if "gap" in row:
            self.broken.add(row["gap"])
            state.update(phase="GAP", gaps=state["gaps"] + 1)
            self.next_publish = 0
        else:
            self.failures = 0
            self.broken.discard(row["channel"])
            self.times[row["channel"]] = row["received_at_ns"]
            state.update(phase="GAP" if self.broken else "RECEIVING", latest=row,
                         last_received_at_ns=row["received_at_ns"], events=state["events"] + 1, error=None)
        self._append(row)

    def run(self):
        state = self.status
        try:
            while True:
                with _reader(self.program, self.spec) as (pid, incoming):
                    state["reader_pid"] = pid
                    self.next_publish = 0
                    while self._poll():
                        try:
                            row = incoming.get(timeout=.05)
                        except queue.Empty:
                            continue
                        if row is None:
                            break
                        self._observe(row)
                    else:
                        return
                self.failures += 1
                state.update(phase="RECONNECTING" if self.failures < 3 else "ERROR",
                             reader_pid=None, error="PUBLIC_STREAM_INTERRUPTED")
                if self.times:
                    state["gaps"] += 1
                    self._append(dict(gap="DISCONNECTED", received_at_ns=time.time_ns()))
                self.times.clear()
                self.broken.clear()
                self.next_publish = 0
                until = time.monotonic() + min(30, .5 * 2**min(6, self.failures - 1))
                while time.monotonic() < until:
                    if not self._poll():
                        return
                    time.sleep(.05)
                state["reconnects"] += 1
        finally:
            self._finish()
            state.update(reader_pid=None, host_pid=None, phase="ERROR" if _running(state) else
                         "PAUSED" if state["attached"] else "STOPPED")
            self._publish()


if __name__ == "__main__":
    program, lane = map(Path, sys.argv[1:])
    if lane.parent.name != "public-feeds" or not _HASH.fullmatch(lane.name):
        raise SystemExit(2)
    with _lock(lane / "host.lock", 0) as owner:
        if owner:
            _Host(program, lane).run()
