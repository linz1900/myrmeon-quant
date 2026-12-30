"""Collect an initial synthetic LIVE_CONTROLLED history in an empty private directory.

All content is supplied directly by the caller. This writer accepts no existing
copy, does not discover paths or invoke executables and never grants authority.
Keep the original copy pin independently before exercising any loss scenario.
"""
from hashlib import sha256
import json
import os
from pathlib import Path
import stat


def _encode(value):
    return json.dumps(value, ensure_ascii=False, allow_nan=False, separators=(",", ":"),
                      sort_keys=True).encode("utf-8")


def _hash(data):
    return sha256(data).hexdigest()


def _require(condition):
    if not condition:
        raise ValueError("Incomplete or ambiguous controlled archive")


def _write(path, data):
    with path.open("xb") as stream:
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())
    with path.open("rb") as stream:
        digest = sha256()
        while block := stream.read(1 << 20):
            digest.update(block)
        _require(digest.hexdigest() == _hash(data))


_HISTORIES = {"worker", "commands", "authority", "external_delivery", "published_checkpoints"}


def _check_location(root):
    _require(root.is_absolute() and ".." not in root.parts)
    if os.name == "nt":
        _require(len(root.drive) == 2 and root.drive.endswith(":"))
    for parent in root.parents:
        info = parent.lstat()
        _require(stat.S_ISDIR(info.st_mode) and not getattr(info, "st_file_attributes", 0) & 0x400)


def capture(root: Path, *, opening: dict, events: list, checkpoint: dict, end_state: str,
            stop: dict, supervisor: dict, binaries: dict, models: bytes, features: list,
            strategies: list, rules: dict, schedules: list, cuts: list, observations: dict) -> str:
    """Create a new, unpublished copy. Return its byte digest for independent retention.

    Binary, model, rule, schedule and outside observation inputs are original bytes.
    Strategies and cuts are native JSON objects. Verification remains a separate step.
    """
    root = Path(root)
    _check_location(root)
    config = opening["config"]
    scope = config["descriptor"]
    _require(scope["mode"] == "LIVE_CONTROLLED" and stop["mode"] == supervisor["mode"] == scope["mode"])
    _require(set(binaries) == {"service", "journal", "worker"})
    _require(set(observations) == _HISTORIES)
    _require(features == sorted(set(features)) and all(type(f) is str and f.strip() == f and f for f in features))
    _require(events and all(row["sequence"] == i and row["schema"] == "myrmeon-domain-event/2"
                            for i, row in enumerate(events, 1)))
    _require(events[-1]["type"] == "SHUTDOWN_BOUNDARY_RECORDED" and supervisor["state"] == "EXITED")
    root.mkdir(mode=0o700)
    objects = root / "objects"
    objects.mkdir(mode=0o700)
    written = set()

    def retain(data):
        _require(type(data) is bytes and data)
        key = _hash(data)
        if key not in written:
            _write(objects / key, data)
            written.add(key)
        return key

    def index(rows, identity):
        result = {}
        for row in rows:
            key = identity(row)
            _require(key and key not in result)
            result[key] = retain(_encode(row))
        return result

    terms = {}
    for version, definition in rules.items():
        _require(type(version) is str and version.strip())
        terms[version] = retain(_encode(dict(schema="myrmeon-rule-input/1", revision=version,
                                             venue=scope["venue"], instrument=scope["instrument"],
                                             product=scope["product"], definition=retain(definition))))
    schedule_keys = [retain(raw) for raw in schedules]
    _require(len(set(schedule_keys)) == len(schedule_keys))
    manifest = dict(schema="myrmeon-run-manifest/1", event_schema="myrmeon-domain-event/2",
                    opening=_hash(_encode(opening)), configuration=_hash(_encode(config)),
                    features=features, models=retain(models), rules=terms, schedules=schedule_keys,
                    strategies=index(strategies, lambda row: row["manifest"]["strategy_id"]),
                    cuts=index(cuts, lambda row: row["cut_ref"]["digest"]),
                    **{key: retain(data) for key, data in binaries.items()})
    frontiers = dict(run_manifest=retain(_encode(manifest)),
                     **{key: retain(data) for key, data in observations.items()})
    copy = _encode(dict(schema="myrmeon-closed-copy/1", opening=opening, checkpoint=checkpoint, events=events,
                        stop=stop, supervisor=supervisor, end_state=end_state, frontiers=frontiers))
    _require(len(copy) <= 64 << 20)
    _write(root / "copy.json", copy)
    return _hash(copy)


def capture_interruption(root: Path, *, original_pin: str, current: bytes, histories: dict,
                         comparison: bytes, previous_manifest: str | None = None,
                         successor_objects: dict[str, bytes] | None = None) -> str:
    """Preserve a second private observation. Retain the returned pin separately.

    Use newly collected histories and the exact comparison observed on disk.
    For a program change supply the old manifest pin and the complete second
    digest-to-bytes inventory from a separately captured stopped copy. Never
    infer new inputs from the old installation. Only the native reader decides
    whether the historical rules and stopped Journal prefix still agree.
    """
    root = Path(root)
    _check_location(root)
    _require(isinstance(original_pin, str) and len(original_pin) == 64
             and all(c in "0123456789abcdef" for c in original_pin))
    _require(set(histories) == _HISTORIES)
    _require(all(type(raw) is bytes and raw for raw in [current, comparison, *histories.values()]))
    _require(max(len(current), len(comparison)) <= 64 << 20)
    root.mkdir(mode=0o700)
    written = set()

    def retain(raw):
        key = _hash(raw)
        if key not in written:
            _write(root / key, raw)
            written.add(key)
        return key

    record = dict(schema="myrmeon-interrupted-archive/1", original=original_pin, current=retain(current),
                  histories={key: retain(data) for key, data in histories.items()},
                  comparison=retain(comparison))
    if previous_manifest is not None or successor_objects is not None:
        _require(isinstance(previous_manifest, str) and len(previous_manifest) == 64
                 and all(c in "0123456789abcdef" for c in previous_manifest))
        _require(type(successor_objects) is dict)
        following = json.loads(current)["frontiers"]["run_manifest"]
        _require(previous_manifest != following and following in successor_objects)
        for digest, data in successor_objects.items():
            _require(type(data) is bytes and data and _hash(data) == digest)
            retain(data)
        report = json.loads(comparison)
        record["schema"] = "myrmeon-interrupted-archive/2"
        record["transition"] = dict(previous_manifest=previous_manifest, next_manifest=following,
                                    **{k: report[k] for k in ("end_sequence", "end_event", "journal")})
    return retain(_encode(record))
