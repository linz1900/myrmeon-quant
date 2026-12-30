"""Off-path storage inventory and scheduled retention of retired archive files."""
from __future__ import annotations

from contextlib import closing
import argparse
import json
import os
import shutil
import sqlite3
import stat
import sys
import time
from pathlib import Path

SUFFIXES = {"raw": ".zst", "normalized": ".parquet"}
SCHEMA = {"type": "object", "properties": {}, "additionalProperties": False}


def linked(path):
    info = path.lstat()
    return stat.S_ISLNK(info.st_mode) or bool(getattr(info, "st_file_attributes", 0) & 1024)


def visit(root):
    for entry in root.iterdir():
        if linked(entry):
            continue
        if entry.is_dir():
            yield from visit(entry)
        elif entry.is_file():
            yield entry


def configuration(path):
    cfg = json.loads(path.read_text(encoding="utf8"))
    roots = {}
    for name, value in cfg["roots"].items():
        directory = Path(value)
        if not directory.is_absolute() or linked(directory) or not directory.is_dir():
            raise ValueError("storage roots must be existing absolute directories")
        directory = directory.resolve(strict=True)
        if any(directory.is_relative_to(r) or r.is_relative_to(directory) for r in roots.values()):
            raise ValueError("storage roots overlap")
        roots[name] = directory
    policy = cfg.get("retention_days", {})
    if any(k not in SUFFIXES or k not in roots or type(v) is not int or v <= 0 for k,v in policy.items()):
        raise ValueError("invalid storage retention policy")
    policy_db = path.with_name(path.name + ".retention.sqlite")
    if policy_db.is_file():
        with closing(sqlite3.connect(policy_db.resolve().as_uri() + "?mode=ro", uri=True)) as db:
            for kind, days in db.execute("SELECT kind,days FROM retention"):
                if kind in roots and kind in SUFFIXES:
                    if days is None:
                        policy.pop(kind, None)
                    else:
                        policy[kind] = days
    return roots, policy


def configure_retention(path, principal, kind, days):
    cfg = json.loads(path.read_text(encoding="utf8"))
    admins = cfg.get("retention_principals", [])
    if not isinstance(admins, list) or principal not in admins:
        raise PermissionError("local retention policy does not authorize this principal")
    roots, _ = configuration(path)
    if kind not in SUFFIXES or kind not in roots:
        raise ValueError("unknown archive class")
    if days is not None and (type(days) is not int or not 0 < days <= 2**63-1):
        raise ValueError("expected positive days or null to disable")
    with closing(sqlite3.connect(path.with_name(path.name + ".retention.sqlite"))) as db, db:
        db.execute("CREATE TABLE IF NOT EXISTS retention (kind TEXT PRIMARY KEY, days INTEGER)")
        db.execute("INSERT OR REPLACE INTO retention VALUES (?,?)", (kind, days))
    return {"kind": kind, "retention_days": days}


def inventory(config, sample_db):
    roots, policy = configuration(config)
    ui = str(Path(__file__).resolve().parents[1] / "ui")
    if ui not in sys.path:
        sys.path.insert(0, ui)
    from capture_roots import configured_roots

    raw_roots = configured_roots({**os.environ, "MYRMEON_STORAGE_CONFIG": str(config)})
    sample_db.parent.mkdir(parents=True, exist_ok=True)
    rows = {}
    with closing(sqlite3.connect(sample_db)) as db, db:
        db.execute("CREATE TABLE IF NOT EXISTS sample (path TEXT PRIMARY KEY, tick REAL, size INTEGER)")
        for name, root in roots.items():
            size = count = 0
            locations = raw_roots if name == "raw" else [root]
            for file in (item for path in locations if path.is_dir() for item in visit(path)):
                try:
                    size += file.stat().st_size
                    count += 1
                except FileNotFoundError:
                    continue
            now = time.time()
            key = os.pathsep.join(map(str, locations))
            previous = db.execute("SELECT tick,size FROM sample WHERE path=?", (key,)).fetchone()
            elapsed = now - previous[0] if previous else None
            rows[name] = {"bytes": size, "files": count, "free_bytes": shutil.disk_usage(root).free,
                          "roots": [str(path) for path in locations],
                          "retention_days": policy.get(name), "sample_interval_s": elapsed,
                          "net_growth_bytes_per_s": (size-previous[1])/elapsed if elapsed and elapsed>0 else None}
            db.execute("INSERT OR REPLACE INTO sample VALUES (?,?,?)", (key, now, size))
    return {"storage": rows, "sampled_unix_s": time.time()}


def cleanup(config, apply=False):
    roots, policy = configuration(config)
    removed = []
    now = time.time()
    for kind, days in policy.items():
        retired = roots[kind] / "retired"
        if not retired.is_dir() or linked(retired):
            continue
        for file in retired.iterdir():
            info = file.lstat()
            if (file.suffix != SUFFIXES[kind] or linked(file) or not stat.S_ISREG(info.st_mode)
                    or info.st_mtime > now - days * 86400):
                continue
            if apply:
                file.unlink()
            removed.append(str(file))
    return removed


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--apply", action="store_true")
    parser.add_argument("--interval-seconds", type=int)
    args = parser.parse_args()
    if args.interval_seconds is not None and args.interval_seconds <= 0:
        parser.error("interval must be positive")
    while True:
        print(json.dumps({"applied": args.apply, "eligible": cleanup(args.config, args.apply)}), flush=True)
        if args.interval_seconds is None:
            break
        time.sleep(args.interval_seconds)
