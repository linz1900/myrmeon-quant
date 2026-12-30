"""Ask the active local desktop workbench to show one fixed destination.

The MCP server and the Tauri desktop have separate processes.  The server writes a
small versioned request into the desktop state directory and starts the desktop
executable of the *currently active* installation.  The already running desktop
watches that directory; a newly started one reads the request during startup.

Opening a window is intentionally not a trading or control operation: the request
contains only a closed page name and a focus flag, never an order, a grant, a file
path or a command to execute.  The frontend copies the request into local view
state and the user keeps making every confirmation in the desktop.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
from typing import Any, Mapping
from uuid import uuid4

from myrmeon_mcp_ledger import atomic_write_text
from myrmeon_mcp_rustbridge import BridgeError

PAGES = ("home", "strategies", "backtest", "paper", "live", "proposals", "orders", "settings")
REQUEST_SCHEMA = "myrmeon-workbench-open/1"
REQUEST_FILE = "open-request.json"
POINTER_SCHEMA = "myrmeon-install-current/1"
_POINTER_DIR = re.compile(r"^versions/[A-Za-z0-9][A-Za-z0-9._-]*$")

SCHEMA = {
    "type": "object",
    "additionalProperties": False,
    "properties": {
        "page": {
            "type": "string",
            "enum": list(PAGES),
            "description": "Fixed workbench destination. Defaults to home.",
        },
        "focus": {
            "type": "boolean",
            "description": "Bring the workbench window to the foreground. Defaults to true.",
        },
    },
}

DESCRIPTION = (
    "Open the local Myrmeon desktop workbench at a fixed destination and optionally bring it "
    "to the foreground. Reuses the single running window. After propose_contract, use "
    "page='proposals' to show Agent proposals for the user's own review. Destinations: "
    "home, strategies, backtest, paper, live, proposals, orders, settings. This only requests "
    "desktop navigation: it writes no contract, places no order, changes no grant and "
    "starts no strategy or service."
)


def _text(env: Mapping[str, str], name: str) -> str:
    value = env.get(name)
    return value.strip() if isinstance(value, str) else ""


def state_directory(config_root: Path, environ: Mapping[str, str] | None = None) -> Path:
    """The shared desktop state root used by Start-Myrmeon-Desktop and the bridge."""
    env = os.environ if environ is None else environ
    configured = _text(env, "MYRMEON_DESKTOP_STATE")
    if configured:
        return Path(configured).expanduser()
    return Path(config_root).expanduser() / "desktop"


def require_settled_selection(prefix: Path) -> None:
    """Only absence of the installer's marker permits using the selection."""
    try:
        (prefix / "selection.pending.json").lstat()
    except FileNotFoundError:
        return
    except OSError as error:
        raise BridgeError("WORKBENCH_UNAVAILABLE", "Cannot verify Myrmeon installation selection.") from error
    raise BridgeError("WORKBENCH_UNAVAILABLE", "Myrmeon installation selection is pending.")


def _unique_fields(pairs):
    # PowerShell and Python must see the same unambiguous selection.
    if len({key.casefold() for key, _ in pairs}) != len(pairs):
        raise ValueError("Duplicate installation pointer field")
    return dict(pairs)


def selected_program(prefix: Path) -> Path:
    """Validate only this install prefix, without environment or user fallback."""
    require_settled_selection(prefix)
    pointer = prefix / "current.json"
    try:
        if pointer.is_symlink():
            raise ValueError("Linked installation pointer")
        document = json.loads(pointer.read_text(encoding="utf-8-sig"), object_pairs_hook=_unique_fields)
    except (OSError, ValueError) as error:
        raise BridgeError("WORKBENCH_UNAVAILABLE", "The active Myrmeon installation pointer is unreadable.") from error
    if not isinstance(document, dict) or document.get("schema") != POINTER_SCHEMA:
        raise BridgeError("WORKBENCH_UNAVAILABLE", "The active Myrmeon installation pointer has an unexpected format.")
    directory = document.get("dir")
    if not isinstance(directory, str) or not _POINTER_DIR.fullmatch(directory):
        raise BridgeError("WORKBENCH_UNAVAILABLE", "The active Myrmeon installation pointer has an invalid directory.")
    try:
        versions = (prefix / "versions").resolve()
        program = (prefix / directory).resolve()
    except OSError as error:
        raise BridgeError("WORKBENCH_UNAVAILABLE", "The active Myrmeon installation directory is unavailable.") from error
    try:
        program.relative_to(versions)
    except ValueError as error:
        raise BridgeError("WORKBENCH_UNAVAILABLE", "The active Myrmeon installation pointer leaves the versions directory.") from error
    if program.parent != versions or program.name != Path(directory).name or not program.is_dir():
        raise BridgeError("WORKBENCH_UNAVAILABLE", "The active Myrmeon installation directory does not exist.")
    require_settled_selection(prefix)
    return program


def _check_selected_program(program: Path) -> None:
    if program.parent.name.lower() == "versions" and selected_program(program.parent.parent) != program:
        raise BridgeError("WORKBENCH_UNAVAILABLE", "Myrmeon installation changed during workbench startup.")


def resolve_program(*, root: Path | None, data_root: Path | None = None,
                    environ: Mapping[str, str] | None = None) -> Path:
    """Resolve the *active* installed version through the installation pointer.

    Installed layout: <prefix>/versions/<slot> is ROOT and <prefix>/current.json
    names the active version.  A source checkout has no relative relation to its
    installation prefix, so it supplies MYRMEON_INSTALL_PREFIX (or uses the
    conventional per-user installation below).  ``root`` is only used as a
    placement hint; no version string or drive is embedded here.
    """
    env = os.environ if environ is None else environ
    candidates: list[Path] = []
    for name in ("MYRMEON_INSTALL_PREFIX", "MYRMEON_INSTALLATION_PREFIX"):
        raw = _text(env, name)
        if raw:
            candidates.append(Path(raw).expanduser())
    if root is not None:
        resolved_root = Path(root).resolve()
        if resolved_root.parent.name.lower() == "versions":
            candidates.append(resolved_root.parent.parent)
    local = _text(env, "LOCALAPPDATA")
    if local:
        candidates.append(Path(local) / "Myrmeon" / "installation")
    if data_root is not None:
        candidates.append(Path(data_root).resolve().parent / "installation")
    seen: set[str] = set()
    for prefix in candidates:
        key = str(prefix.resolve()) if prefix.exists() else str(prefix)
        if key in seen:
            continue
        seen.add(key)
        # A first installation may have a marker before it has a pointer.
        # Never fall through to a different installation during selection.
        require_settled_selection(prefix)
        pointer = prefix / "current.json"
        if pointer.is_file():
            return selected_program(prefix)
    raise BridgeError(
        "WORKBENCH_UNAVAILABLE",
        "No active Myrmeon installation pointer was found. Set MYRMEON_INSTALL_PREFIX for a development checkout.",
    )


def desktop_executable(program: Path) -> Path:
    names = ("Myrmeon.exe", "Myrmeon") if os.name == "nt" else ("Myrmeon", "Myrmeon.exe")
    for name in names:
        executable = program / "desktop" / name
        if executable.is_file():
            return executable
    raise BridgeError("WORKBENCH_UNAVAILABLE", "The active Myrmeon installation has no desktop workbench executable.")


def _desktop_environment(*, program: Path, state_dir: Path, config_root: Path, data_root: Path,
                          principal: str, environ: Mapping[str, str]) -> dict[str, str]:
    """Inherit the MCP environment and bind desktop paths to the active version.

    This is the Python counterpart of the environment established by
    Start-Myrmeon-Desktop.ps1.  Keep it explicit so an upgraded active version
    never reuses binaries or bridge paths from the MCP server's older directory.
    """
    env = dict(environ)
    suffix = ".exe" if os.name == "nt" else ""
    bin_dir = program / "bin"

    def binary(name: str) -> str:
        return str(bin_dir / (name + suffix))

    env.update({
        "PYTHONDONTWRITEBYTECODE": "1",
        "MYRMEON_MCP_PRINCIPAL": principal,
        "MYRMEON_MCP_GRANT_FILE": str(config_root / "grants.json"),
        "MYRMEON_MCP_CONTROL_CONFIG": str(config_root / "control.json"),
        "MYRMEON_MCP_RESEARCH_CATALOG": str(config_root / "research-catalog.json"),
        "MYRMEON_MCP_BACKTEST_PRESETS": str(config_root / "backtest-presets.json"),
        "MYRMEON_MCP_STATE_DIR": str(config_root / "runtime" / "mcp"),
        "MYRMEON_MCP_STRATEGY_STATE_DIR": str(config_root / "runtime" / "strategies"),
        "MYRMEON_MCP_AUDIT_LOG": str(config_root / "runtime" / "logs" / "mcp-audit.jsonl"),
        "MYRMEON_DATA_ROOT": str(data_root),
        "MYRMEON_DESKTOP_CONFIG_ROOT": str(config_root),
        "MYRMEON_DESKTOP_ROOT": str(program),
        "MYRMEON_DESKTOP_STATE": str(state_dir),
        "MYRMEON_DESKTOP_BRIDGE": str(program / "desktop" / "bridge" / "workbench_bridge.py"),
        "MYRMEON_UI_BIN_DIR": str(bin_dir),
        "MYRMEON_UI_ORDER_CACHE_DIR": str(config_root / "runtime" / "ui" / "order-cache"),
        "MYRMEON_MCP_CONTROL_BIN": binary("myrmeon-control"),
        "MYRMEON_DESKTOP_CONTROL": binary("myrmeon-control"),
        "MYRMEON_MCP_SUPERVISOR_BIN": binary("myrmeon-supervisor"),
        "MYRMEON_MCP_REPLAY_BIN": binary("myrmeon-replay"),
        "MYRMEON_MCP_READER_BIN": binary("myrmeon-reader"),
        "MYRMEON_MCP_COMPONENTS_BIN": str(bin_dir / "examples" / ("list_components" + suffix)),
        "MYRMEON_MCP_VALIDATOR_BIN": str(bin_dir / "examples" / ("validate_strategy_manifest" + suffix)),
    })
    approvals = config_root / "approvals.json"
    if approvals.is_file():
        env["MYRMEON_MCP_APPROVAL_FILE"] = str(approvals)
    else:
        env.pop("MYRMEON_MCP_APPROVAL_FILE", None)
    if not _text(env, "MYRMEON_STORAGE_CONFIG"):
        env["MYRMEON_STORAGE_CONFIG"] = str(config_root / "storage.json")
    python = Path(sys.executable)
    windowless = python.with_name("pythonw.exe" if os.name == "nt" else "pythonw")
    env["MYRMEON_DESKTOP_PYTHON"] = str(windowless if windowless.is_file() else python)
    return env


def open_workbench(*, page: str, focus: bool, state_dir: Path, program: Path,
                   config_root: Path, data_root: Path, principal: str,
                   environ: Mapping[str, str] | None = None) -> dict[str, Any]:
    """Write a navigation request and start the active desktop (single-instance aware)."""
    if not isinstance(page, str) or page not in PAGES:
        raise BridgeError("INVALID_ARGUMENTS", "page must be one of: " + ", ".join(PAGES))
    if type(focus) is not bool:
        raise BridgeError("INVALID_ARGUMENTS", "focus must be a boolean")
    executable = desktop_executable(program)
    request_id = uuid4().hex
    document = {
        "schema": REQUEST_SCHEMA,
        "request_id": request_id,
        "page": page,
        "focus": focus,
        "created_at_ns": time.time_ns(),
    }
    request_path = Path(state_dir) / REQUEST_FILE
    _check_selected_program(program)
    try:
        atomic_write_text(request_path, json.dumps(document, separators=(",", ":"), sort_keys=True))
    except OSError as error:
        raise BridgeError("WORKBENCH_UNAVAILABLE", "Cannot write the workbench open request.") from error
    env = _desktop_environment(program=program, state_dir=Path(state_dir), config_root=Path(config_root),
                               data_root=Path(data_root), principal=principal,
                               environ=os.environ if environ is None else environ)
    flags = 0
    if os.name == "nt":
        flags = getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0) | getattr(subprocess, "DETACHED_PROCESS", 0)
    try:
        _check_selected_program(program)
        process = subprocess.Popen(
            [str(executable)],
            cwd=str(program),
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            close_fds=True,
            creationflags=flags,
        )
    except (OSError, BridgeError) as error:
        try:
            current = json.loads(request_path.read_text(encoding="utf-8"))
            if isinstance(current, dict) and current.get("request_id") == request_id:
                request_path.unlink()
        except (OSError, ValueError):
            pass
        if isinstance(error, BridgeError):
            raise
        raise BridgeError("WORKBENCH_UNAVAILABLE", "Cannot start the desktop workbench executable.") from error
    return {
        "page": page,
        "focus": focus,
        "request_id": request_id,
        "status": "REQUESTED",
        "desktop_started": True,
        "desktop_pid": int(getattr(process, "pid", 0) or 0),
    }
