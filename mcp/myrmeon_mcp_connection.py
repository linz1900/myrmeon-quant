"""Last ordinary MCP interaction, for display only. Never a grant or a dispatch gate."""

from __future__ import annotations

import json
import os
from pathlib import Path
import re
import time

from myrmeon_mcp_ledger import atomic_write_text, canonical_json, sha256_text
from myrmeon_mcp_policy import GrantStore, PolicyError
from myrmeon_mcp_rustbridge import BridgeError
from myrmeon_mcp_workbench_open import selected_program

SCHEMA = "myrmeon-mcp-connection/1"
RECENT_MS = 120_000
_VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+(?:[-+][a-zA-Z0-9.-]+)?")
_FIELDS = {"schema", "version", "slot", "observed_at_ms", "pid", "started"}


def _process_start(pid: int) -> int | None:
    """Match a live process incarnation. Never signal it or open it for modification."""
    if os.name != "nt":
        try:
            fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
            return None if fields[0] in ("Z", "X") else int(fields[19])
        except (OSError, ValueError, IndexError):
            return None

    import ctypes as c
    from ctypes import wintypes as w

    api = c.WinDLL("kernel32")
    api.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]
    api.OpenProcess.restype = w.HANDLE
    api.GetProcessTimes.argtypes = [w.HANDLE] + [c.POINTER(w.FILETIME)] * 4
    api.WaitForSingleObject.argtypes = [w.HANDLE, w.DWORD]
    api.CloseHandle.argtypes = [w.HANDLE]
    # PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, non-blocking observation only.
    handle = api.OpenProcess(0x00101000, False, pid)
    if not handle:
        return None
    try:
        times = [w.FILETIME() for _ in range(4)]
        if api.GetProcessTimes(handle, *times) and api.WaitForSingleObject(handle, 0) == 258:
            return times[0].dwHighDateTime << 32 | times[0].dwLowDateTime
        return None
    finally:
        api.CloseHandle(handle)


def _location(data_root, grant_file, principal):
    if not principal or not data_root or not grant_file or not Path(grant_file).is_absolute():
        raise ValueError("Unknown desktop binding")
    directory = Path(data_root).resolve(strict=True) / "mcp"
    binding = sha256_text(canonical_json([os.path.normcase(str(grant_file)), principal]))
    path = directory / f"connection-{binding}.json"
    if directory.is_symlink() or path.is_symlink() or path.resolve() != path:
        raise ValueError("Unexpected diagnostics link")
    return path


def _slot(root):
    return sha256_text(os.path.normcase(str(root)))


def record_connection(*, root, data_root, version, grant_file, principal) -> None:
    """Called only on public list/call traffic. One replaceable observation per binding."""
    try:
        if root.parent.name.lower() != "versions" or not _VERSION.fullmatch(version):
            return
        path = _location(data_root, grant_file, principal)
        pid = os.getpid()
        started = _process_start(pid)
        if started:
            row = dict(schema=SCHEMA, version=version, slot=_slot(root), pid=pid,
                       started=started, observed_at_ms=time.time_ns() // 1_000_000)
            atomic_write_text(path, canonical_json(row))
    except Exception:
        # Diagnostic storage failure must never fail, replay or change the real request.
        return


def _read(path, limit):
    def unique(pairs):
        value = dict(pairs)
        if len(value) != len(pairs):
            raise ValueError("Duplicate diagnostic field")
        return value

    if path.is_symlink():
        raise ValueError("Linked diagnostic metadata")
    with path.open("rb") as handle:
        raw = handle.read(limit + 1)
    if len(raw) > limit:
        raise ValueError("Oversized diagnostic metadata")
    value = json.loads(raw.decode("utf-8-sig"), object_pairs_hook=unique)
    if not isinstance(value, dict):
        raise ValueError("Invalid diagnostic metadata")
    return value


def _selected(root):
    """The desktop already pins current.json. Check its selected generation, not version alone."""
    if root.parent.name.lower() != "versions":
        raise ValueError("No installed selector")
    prefix = root.parent.parent
    selected = selected_program(prefix)
    pointer = _read(prefix / "current.json", 64 * 1024)
    manifest = _read(selected / "install-manifest.json", 16 * 1024 * 1024)
    version = pointer.get("version")
    tag = pointer.get("tag")
    if (not _VERSION.fullmatch(version) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*", tag)
            or tag.endswith(".") or manifest.get("schema") != "myrmeon-install-manifest/1"
            or Path(manifest["prefix"]) != prefix or Path(pointer.get("prefix", prefix)) != prefix
            or any(pointer.get(k) != manifest.get(k) for k in ("dir", "version", "tag", "slot_id"))):
        raise ValueError("Unknown install identity")
    name = version if tag.lower() == "default" else f"{version}-{tag}"
    if "slot_id" in pointer or "slot_id" in manifest:
        if not re.fullmatch(r"[0-9a-f]{32}", pointer["slot_id"]):
            raise ValueError("Invalid installation generation")
        name += "-g" + pointer["slot_id"]
    if (selected != root or selected.name != name or pointer["dir"] != f"versions/{name}"
            or pointer["install_manifest"] != f"versions/{name}/install-manifest.json"):
        raise ValueError("Desktop selection changed")
    return version


def read_connection(*, root, data_root, grant_file, principal) -> dict:
    """Report only a recent observed interaction. Idle or unreachable does not mean revoked."""
    result = dict(status="UNVERIFIED", installed_version=None, connected_version=None, same_slot=None,
                  observed_at_ms=None, expires_at_ms=None, effective_scopes=None)
    try:
        version = result["installed_version"] = _selected(root)
        path = _location(data_root, grant_file, principal)
        try:
            row = _read(path, 2048)
        except FileNotFoundError:
            return dict(result, status="ABSENT")
        now = time.time_ns() // 1_000_000
        if (set(row) != _FIELDS or row["schema"] != SCHEMA or not _VERSION.fullmatch(row["version"])
                or not re.fullmatch(r"[0-9a-f]{64}", row["slot"])
                or any(type(row[k]) is not int or row[k] <= 0 for k in ("pid", "started", "observed_at_ms"))
                or row["pid"] > 0xffffffff or row["observed_at_ms"] > now):
            return result
        same = row["slot"] == _slot(root)
        observed = row["observed_at_ms"]
        result.update(connected_version=row["version"], observed_at_ms=observed, same_slot=same)
        expires = observed + RECENT_MS
        if now >= expires or _process_start(row["pid"]) != row["started"]:
            return dict(result, status="STALE")
        if not same or row["version"] != version:
            return dict(result, status="RECONNECT_AFTER_UPGRADE")

        # The same policy used by public dispatch is reread for this binding. Never trust
        # a persisted list of scopes or mistake a missing grant store for an empty grant.
        try:
            grant = GrantStore(Path(grant_file), principal).require_capabilities()
        except (PolicyError, OSError, ValueError):
            return dict(result, status="RECENT", expires_at_ms=expires)
        if grant["expires_at_ns"] is not None:
            expires = min(expires, grant["expires_at_ns"] // 1_000_000)
        if time.time_ns() // 1_000_000 >= expires:
            return dict(result, status="STALE")
        return dict(result, status="RECENT", expires_at_ms=expires, effective_scopes=grant["granted_scopes"])
    except (BridgeError, OSError, TypeError, ValueError, KeyError, RuntimeError):
        return result
