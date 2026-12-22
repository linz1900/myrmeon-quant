"""Bounded queries used by the Streamlit workbench."""

from __future__ import annotations

import asyncio
from dataclasses import dataclass
from ipaddress import ip_address
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
from typing import Any

ROOT = Path(__file__).resolve().parent.parent
MCP_DIR = ROOT / "mcp"
sys.path.insert(0, str(MCP_DIR))

from myrmeon_mcp_env import user_dirs
from myrmeon_mcp_policy import WORKBENCH_READS as MCP_READS
from myrmeon_mcp_rustbridge import RustBridge, minimal_env

MODES = ("PAPER", "LIVE")
PAGE_SIZE = 25
VIEW_SECTIONS = frozenset({"market", "assets", "positions", "performance", "risk", "fees",
                           "orders", "fills", "exceptions"})
STRATEGY_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.:/-]{0,127}\Z")


class ReadUnavailable(Exception):
    """A public description of the unavailable read, excluding backend diagnostics."""


def objects(value: Any) -> list[dict[str, Any]]:
    if not isinstance(value, list):
        return []
    return [row for row in value if isinstance(row, dict)]


def mapping(value: Any) -> dict[str, Any]:
    return value if isinstance(value, dict) else {}


def _env_path(name: str) -> Path | None:
    value = os.environ.get(name, "").strip()
    return Path(value).expanduser().resolve() if value else None


@dataclass(frozen=True)
class WorkspaceConfig:
    binary_dir: Path
    control_path: Path | None
    operator_path: Path | None

    @classmethod
    def load(cls, mode: str) -> WorkspaceConfig:
        installed = ROOT / "bin"
        control = _env_path(f"MYRMEON_UI_{mode}_CONTROL_CONFIG")
        if control is None and not os.environ.get("MYRMEON_UI_RUN_SOURCES"):
            shared = _env_path("MYRMEON_MCP_CONTROL_CONFIG") or user_dirs()[0] / "control.json"
            if shared.is_file():
                try:
                    with shared.open("rb") as handle:
                        config = mapping(json.loads(handle.read(100_001)))
                    if config.get("mode") == mode:
                        control = shared
                except (OSError, ValueError):
                    raise ReadUnavailable("本地控制配置不可用，或运行模式与配置不符。")
        return cls(
            binary_dir=_env_path("MYRMEON_UI_BIN_DIR") or (
                installed if installed.is_dir() else ROOT / "native" / "target" / "release"
            ),
            control_path=control,
            operator_path=None,
        )


def control_scope(path: Path | None, mode: str) -> str:
    if path is None:
        raise ReadUnavailable("此运行模式尚未配置本地控制连接。")
    try:
        if path.stat().st_size > 100_000:
            raise ValueError("control config too large")
        with path.open(encoding="utf-8-sig") as handle:
            config = mapping(json.load(handle))
        host, _, port = config["control_addr"].rpartition(":")
        if not ip_address(host.strip("[]")).is_loopback or not 0 < int(port) < 65536:
            raise ValueError("control address is not numeric loopback")
        if config["mode"] != mode or not isinstance(config["scope"], str) or not config["scope"]:
            raise ValueError("control scope mismatch")
        return config["scope"]
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as cause:
        raise ReadUnavailable("本地控制配置不可用，或运行模式与配置不符。") from cause


class Workspace:
    def __init__(self, mode: str, config: WorkspaceConfig | None = None):
        self.mode = mode
        self.config = config if config is not None else WorkspaceConfig.load(mode)
        suffix = ".exe" if os.name == "nt" else ""
        bin_dir = self.config.binary_dir
        self.executable = bin_dir / ("myrmeon-control" + suffix)
        self.bridge = RustBridge(
            ROOT,
            bin_dir / "examples" / ("list_components" + suffix),
            bin_dir / "examples" / ("validate_strategy_manifest" + suffix),
            bin_dir / ("myrmeon-replay" + suffix),
            self.executable,
            ROOT / "native" / "myrmeon-runtime" / "src" / "market_adapter.rs",
            timeout_ms=6000,
        )

    def _read(self, action: str, **options: Any) -> dict[str, Any]:
        path = self.config.control_path
        scope = control_scope(path, self.mode)
        result = self.bridge.control(path, action, **options)
        reply = mapping(result.get("reply"))
        if not result.get("ok"):
            raise ReadUnavailable("当前无法连接本地控制服务。")
        if action == "status":
            if reply.get("type") != "STATUS_REPORT" or reply.get("mode") != self.mode or reply.get("scope") != scope:
                raise ReadUnavailable("控制服务未返回当前模式和范围的状态。")
        elif reply.get("status") != "OK":
            if reply.get("reason") == "RUN_IDENTITY_MISMATCH":
                raise ReadUnavailable("运行实例已变化或不属于当前控制范围。请刷新目录。")
            if reply.get("reason") == "RUN_LEDGER_SHARED":
                raise ReadUnavailable("无法将当前账本归属到所选安装。")
            raise ReadUnavailable("当前控制范围没有提供这项读取。")
        return reply

    def status(self, *, historical_performance: bool = False) -> dict[str, Any]:
        return self._read("status", historical_performance=historical_performance)

    def strategy_directory(self) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
        reply = self._read("strategy-status")
        if not isinstance(reply.get("strategies"), list):
            raise ReadUnavailable("控制服务未提供策略目录。")
        return objects(reply["strategies"]), objects(reply.get("superseded"))

    def strategies(self) -> list[dict[str, Any]]:
        return self.strategy_directory()[0]

    def request_view(self, request: dict[str, Any]) -> dict[str, Any]:
        with TemporaryDirectory(prefix="myrmeon-view-") as directory:
            path = Path(directory) / "view.json"
            path.write_text(json.dumps(request), encoding="utf-8")
            return self._read("strategy-view", request_path=path)

    def view(self, section: str, strategy: str | None = None, offset: int = 0) -> dict[str, Any]:
        if section not in VIEW_SECTIONS or type(offset) is not int or offset < 0:
            raise ValueError("Unsupported read section or page")
        request: dict[str, Any] = {"section": section}
        if section != "market":
            if not isinstance(strategy, str) or not STRATEGY_ID.fullmatch(strategy):
                raise ReadUnavailable("没有可读取的策略标识。")
            request.update(strategy_id=strategy, offset=offset, limit=PAGE_SIZE)
        reply = self.request_view(request)
        if section != "market" and (
            reply.get("mode") != self.mode or reply.get("strategy_id") != strategy
            or reply.get("section") != section
        ):
            raise ReadUnavailable("控制服务未返回所选策略的读数。")
        return reply

    def market_for(self, venue: str, product: str, instrument: str) -> dict[str, Any]:
        return self.request_view({"section": "market", "venue": venue, "product": product, "instrument": instrument})

    def learning_metrics(self, row: dict[str, Any], *, registry: Path | None = None) -> list[dict[str, Any]]:
        registry = registry or _env_path("MYRMEON_UI_PAPER_ORDER_REGISTRY")
        if self.mode != "PAPER" or registry is None:
            return []
        digest = row.get("validation_digest")
        if not isinstance(digest, str) or re.fullmatch(r"[a-f0-9]{64}", digest) is None:
            return []
        strategy = row.get("strategy_id")
        try:
            with registry.open("rb") as handle:
                raw = handle.read(4 * 1024 * 1024 + 1)
            envelope = mapping(json.loads(raw)) if len(raw) <= 4 * 1024 * 1024 else {}
            installed = mapping(mapping(envelope.get("entries")).get(strategy))
            binding = ("strategy_id", "strategy_version", "install_id", "manifest_digest", "validation_digest")
            if (envelope.get("schema") != "myrmeon-paper-registry/1"
                    or envelope.get("scope") != control_scope(self.config.control_path, self.mode)
                    or not all(row.get(key) and row.get(key) == installed.get(key) for key in binding)):
                return []
            workers = registry.with_suffix(".workers").resolve()
            trace = (workers / digest / "decisions" / "worker-trace.jsonl").resolve()
            if trace.parent.parent != workers / digest or not trace.is_file():
                return []
            with trace.open("rb") as handle:
                length = handle.seek(0, os.SEEK_END)
                handle.seek(max(0, length - 192 * 1024))
                tail = handle.read(192 * 1024)
        except (OSError, ValueError, TypeError) as error:
            raise ReadUnavailable("本地学习记录不可读。") from error
        lines = tail.split(b"\n")
        if length > len(tail):
            lines = lines[1:]
        expected_run = mapping(installed.get("order_timeline")).get("logical_run")
        for line in reversed(lines[:-1]):
            try:
                event = mapping(json.loads(line))
            except (ValueError, UnicodeError):
                continue
            if (event.get("schema") != "myrmeon-worker-trace/1" or event.get("strategy") != strategy
                    or expected_run is not None and event.get("run") != expected_run):
                continue
            metrics = [{"instance": instance, "as_of": event.get("logical_ns"),
                        **{field: value.get(field) for field in
                           ("model_version", "last_loss", "fit_count_this_process", "pending_labels")}}
                       for instance, value in mapping(event.get("component_diagnostics")).items()
                       if isinstance(value, dict) and value.get("training") == "online"]
            if metrics:
                return metrics[:12]
        return []

    def credential_status(self) -> list[dict[str, Any]]:
        env = minimal_env()
        for key in ("LOCALAPPDATA", "XDG_DATA_HOME", "HOME"):
            if key in os.environ:
                env[key] = os.environ[key]
        try:
            result = subprocess.run(
                [str(self.executable), "credentials", "status"], env=env, cwd=ROOT,
                capture_output=True, timeout=6, check=True,
                creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
            )
            doc = mapping(json.loads(result.stdout))
        except (OSError, ValueError, subprocess.SubprocessError) as cause:
            raise ReadUnavailable("本机凭据状态不可用。") from cause
        if doc.get("ok") is not True or not isinstance(doc.get("accounts"), list):
            raise ReadUnavailable("本机凭据状态不可用。")
        fields = ("account_id", "venue", "product", "environment", "account_scope",
                  "signature_type", "revision", "state", "verification",
                  "live_enabled", "updated_at_ns", "credential_ref", "last_verified_at_ns")
        return [{key: account.get(key) for key in fields} for account in objects(doc["accounts"])]


@dataclass(frozen=True)
class Timeline:
    records: list[dict[str, Any]]
    unreadable_rows: bool


def runtime_timeline(workspace: Workspace) -> Timeline | None:
    scope = control_scope(workspace.config.control_path, workspace.mode)
    configured = os.environ.get(f"MYRMEON_UI_{workspace.mode}_DIAGNOSTICS", "")
    paths = [Path(item).expanduser().resolve() for item in configured.split(os.pathsep) if item.strip()]
    if not paths:
        return None
    events: dict[str, dict[str, Any]] = {}
    unreadable_rows = False
    for path in paths[:8]:
        try:
            with path.open("rb") as log:
                start = max(0, log.seek(0, os.SEEK_END) - 128 * 1024)
                log.seek(start)
                data = log.read(128 * 1024)
        except FileNotFoundError:
            continue
        except OSError as cause:
            raise ReadUnavailable("本地管理诊断暂不可读。") from cause
        lines = data.split(b"\n")
        # The first row may have started before the bounded tail. The final row may still be writing.
        lines = lines[1:-1] if start else lines[:-1]
        for line in lines:
            if not line.strip():
                continue
            try:
                row = mapping(json.loads(line))
            except ValueError:
                unreadable_rows = True
                continue
            event_id = row.get("event_id")
            if (
                row.get("schema") == "myrmeon-fault-observation/1"
                and row.get("mode") in (None, workspace.mode)
                and row.get("scope") in (None, scope)
                and type(row.get("observed_at_ns")) is int
                and isinstance(event_id, str) and event_id
            ):
                events[event_id] = row
    records = sorted(events.values(), key=lambda row: row["observed_at_ns"], reverse=True)[:30]
    return Timeline(records, unreadable_rows)


def local_workbench() -> bool:
    if os.environ.get("MYRMEON_DESKTOP_ROOT"):
        return True
    try:
        from streamlit import get_option
    except ModuleNotFoundError:
        # Headless callers (the desktop bridge) are local by construction: the
        # process is spawned by the local window and opens no listener.
        return True

    return get_option("server.address") in ("127.0.0.1", "::1", "localhost")


def research_enabled() -> bool:
    if local_workbench():
        return True
    grant = _env_path("MYRMEON_MCP_GRANT_FILE") or user_dirs()[0] / "grants.json"
    return grant.is_file()


def viewer_mcp_env():
    return {key: value for key, value in os.environ.items()
            if (key.startswith("MYRMEON_MCP_") and key != "MYRMEON_MCP_APPROVAL_FILE")
            or key in {"MYRMEON_STORAGE_CONFIG", "MYRMEON_DATA_ROOT"}
            or key in {"LOCALAPPDATA", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "HOME"}}


def viewer_mcp_parameters():
    from mcp import StdioServerParameters

    args = [str(MCP_DIR / "myrmeon_mcp_server.py")]
    if local_workbench():
        args.append("--local-workbench")
    return StdioServerParameters(command=sys.executable, args=args, cwd=str(ROOT), env=viewer_mcp_env())


def research(queries: list[tuple[str, dict[str, Any]]]) -> list[dict[str, Any] | ReadUnavailable]:
    if not research_enabled():
        raise ReadUnavailable("尚未为工作台配置 MCP 研究主体和授权。")
    if any(tool not in MCP_READS for tool, _ in queries):
        raise ValueError("Workbench may only call approved read tools")

    async def get_results() -> list[dict[str, Any] | ReadUnavailable]:
        from mcp import Client

        results: list[dict[str, Any] | ReadUnavailable] = []
        async with asyncio.timeout(12), Client(viewer_mcp_parameters(), mode="legacy") as client:
            for tool, arguments in queries:
                result = await client.call_tool(tool, arguments)
                doc = mapping(result.structured_content)
                if result.is_error or doc.get("ok") is not True:
                    results.append(ReadUnavailable("MCP 没有返回这项查询，或当前授权不允许读取。"))
                else:
                    results.append(doc)
        return results

    try:
        return asyncio.run(get_results())
    except Exception as cause:
        raise ReadUnavailable("当前无法读取本地 MCP 研究服务。") from cause
