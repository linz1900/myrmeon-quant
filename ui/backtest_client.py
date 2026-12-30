"""Scoped calls to the installed local MCP research interface."""
from __future__ import annotations

import asyncio
import base64
import hashlib
import json
import re

from candles import RecordedBars, TRADE_CHANNELS
from workspace_panel import MCP_READS, research_enabled, viewer_mcp_parameters
from myrmeon_mcp_policy import WORKBENCH_RESEARCH_ACTIONS


class BacktestError(Exception):
    def __init__(self, code: str, detail: str = ""):
        super().__init__(detail or code)
        self.code = code
        self.detail = detail[:500]


class BacktestSession:
    def __init__(self, client):
        self.client = client

    async def call(self, tool, args):
        if tool not in MCP_READS and tool not in WORKBENCH_RESEARCH_ACTIONS:
            raise BacktestError("VIEWER_READ_ONLY")
        result = await self.client.call_tool(tool, args)
        body = result.structured_content
        if not isinstance(body, dict):
            raise BacktestError("MCP_REPLY_INVALID")
        if result.is_error or body.get("ok") is not True:
            detail = body.get("detail") or (json.dumps(body["errors"], ensure_ascii=False) if body.get("errors") else "")
            raise BacktestError(str(body.get("error") or "MCP_TOOL_REFUSED"), str(detail)[:500])
        return body


async def _run(callback, timeout):
    from mcp import Client

    parameters = viewer_mcp_parameters()
    async with asyncio.timeout(timeout), Client(parameters, mode="legacy", read_timeout_seconds=timeout) as client:
        return await callback(BacktestSession(client))


# Exceptions that must never be converted into a research error: they carry the
# caller's normal shutdown, interrupt and cancellation semantics.
CONTROL_FLOW = (asyncio.CancelledError, KeyboardInterrupt, SystemExit, GeneratorExit)


def _leaves(error):
    """Flatten a (possibly nested) exception group into its leaf exceptions."""
    if isinstance(error, BaseExceptionGroup):
        for item in error.exceptions:
            yield from _leaves(item)
    else:
        yield error


def run(callback, timeout=45):
    if not research_enabled():
        raise BacktestError("RESEARCH_NOT_CONFIGURED")
    try:
        return asyncio.run(_run(callback, timeout))
    except BacktestError:
        raise
    except TimeoutError as error:
        raise BacktestError("RESEARCH_TIMEOUT") from error
    except BaseExceptionGroup as group:
        # The MCP SDK runs the stdio transport in an anyio task group, so a failed
        # connection arrives as a BaseExceptionGroup. `except Exception` cannot catch
        # it, which used to let the raw group escape to the console.
        leaves = list(_leaves(group))
        if any(isinstance(leaf, CONTROL_FLOW) for leaf in leaves):
            raise
        for leaf in leaves:
            if isinstance(leaf, BacktestError):
                raise leaf from group
        # A transport/provider failure is not an authorization answer: say so plainly.
        detail = ",".join(sorted({type(leaf).__name__ for leaf in leaves}))[:200]
        raise BacktestError("RESEARCH_UNAVAILABLE", detail) from group
    except Exception as error:
        # Some MCP SDK versions wrap application errors inside their stdio task group.
        for leaf in _leaves(error):
            if isinstance(leaf, BacktestError):
                raise leaf from error
        detail = f"{type(error).__name__}: {error}"[:200]
        raise BacktestError("RESEARCH_UNAVAILABLE", detail) from error


def discovery(strategy_id=None, strategy_version=None, manifest_digest=None):
    async def call(session):
        options = {key: value for key, value in (("strategy_id", strategy_id),
                   ("strategy_version", strategy_version), ("manifest_digest", manifest_digest)) if value}
        versions = await session.call("list_backtest_versions", options)
        runs = []
        query = {**options, "limit": 100}
        while True:
            page = await session.call("list_backtest_runs", query)
            runs.extend(page["runs"])
            if not page.get("before"):
                return versions["versions"], runs
            if query.get("before") == page["before"]:
                raise BacktestError("REPORT_PAGE_CURSOR_INVALID")
            query["before"] = page["before"]
    return run(call)


def request(tool, arguments=None, *, timeout=45):
    async def call(session):
        return await session.call(tool, arguments or {})
    return run(call, timeout=timeout)


def submit(arguments):
    """Return the durable receipt; the existing independent Supervisor owns replay.

    Closing this stdio connection or leaving the page must not cancel a run. The
    UI polls get_task and preserves command_id if receipt delivery is uncertain.
    """
    return request("submit_backtest", arguments, timeout=120)


def _check_page(page, task, name, offset):
    if (page.get("task_id") != task["task_id"] or page.get("field") != name
            or page.get("report_sha256") != task["report_sha256"]
            or page.get("report_size_bytes") != task["report_size_bytes"]
            or page.get("offset") != offset):
        raise BacktestError("REPORT_PAGE_IDENTITY_CHANGED")


async def _report_info(session, task_id, task):
    if task.get("task_id") != task_id or task.get("task_type") != "BACKTEST":
        raise BacktestError("BACKTEST_TASK_IDENTITY_MISMATCH")
    if (task.get("report_identity") != "PINNED"
            or not re.fullmatch(r"[0-9a-f]{64}", str(task.get("report_sha256")))
            or type(task.get("report_size_bytes")) is not int or task["report_size_bytes"] <= 0):
        raise BacktestError("NATIVE_REPORT_UNVERIFIED", task_id)
    info = await session.call("read_backtest_result", {"task_id": task_id, "limit": 1})
    _check_page(info, task, None, 0)
    if info.get("sha256") != task["report_sha256"] or info.get("size_bytes") != task["report_size_bytes"]:
        raise BacktestError("REPORT_PAGE_IDENTITY_CHANGED")
    return info


def comparison(task_id):
    async def call(session):
        task = (await session.call("get_task", {"task_id": task_id}))["task"]
        if task.get("task_type") != "BACKTEST" or task.get("result_may_be_presented_as_complete") is not True:
            raise BacktestError("BACKTEST_RESULT_UNAVAILABLE")
        info = await _report_info(session, task_id, task)
        wanted = ("equity_summary", "equity_curve", "research_window", "data_quality", "input", "fills", "ledger", "effective_configuration", "simulation_assumptions", "liquidity_model")
        data = {key: await field(session, task, key) for key in wanted if key in info.get("fields", [])}
        return task, data
    return run(call, timeout=100)


def get_task(task_id):
    async def call(session):
        result = await session.call("get_task", {"task_id": task_id})
        return result["task"]
    return run(call, timeout=15)


async def field(session, task, name):
    params = {"task_id": task["task_id"], "field": name, "limit": 98_304}
    first = await session.call("read_backtest_result", params)
    _check_page(first, task, name, 0)
    if "result" in first:
        if first.get("next_offset") is not None:
            raise BacktestError("REPORT_PAGE_CURSOR_INVALID")
        return first["result"]
    total, digest = first["size_bytes"], first["sha256"]
    parts = bytearray()
    page = first
    while True:
        if page["size_bytes"] != total or page["sha256"] != digest:
            raise BacktestError("REPORT_PAGE_IDENTITY_CHANGED")
        block = base64.b64decode(page["base64"], validate=True)
        if not block:
            raise BacktestError("REPORT_PAGE_CURSOR_INVALID")
        parts.extend(block)
        offset = page["next_offset"]
        if offset is None:
            break
        if offset != len(parts) or offset >= total:
            raise BacktestError("REPORT_PAGE_CURSOR_INVALID")
        page = await session.call("read_backtest_result", {**params, "offset": offset})
        _check_page(page, task, name, offset)
    if len(parts) != total or hashlib.sha256(parts).hexdigest() != digest:
        raise BacktestError("REPORT_HASH_MISMATCH")
    return json.loads(parts)


def result(task_id):
    async def call(session):
        task = (await session.call("get_task", {"task_id": task_id}))["task"]
        info = await _report_info(session, task_id, task)
        available = set(info.get("fields", ()))
        names = ("execution_scope", "equity_summary", "equity_curve", "orders_log", "fills_log",
                 "execution_summary", "decisions", "no_order", "rejected",
                 "ledger", "outcome", "input", "logical_time", "research_window", "data_quality",
                 "strategy_id", "strategy_version", "manifest_digest", "orders", "fills", "fees", "prediction_settlement",
                 "effective_configuration", "simulation_assumptions", "execution_model", "liquidity_model", "source_digests")
        projected = {name: await field(session, task, name) for name in names if name in available}
        return {**projected, "report_sha256": info.get("sha256"), "full_outcome": info.get("outcome")}
    return run(call, timeout=180)


def replay_sources(report):
    """Only checksum-pinned trade inputs declared by THIS report are eligible."""
    scope = report.get("execution_scope") or {}
    coverage = {row.get("source"): row.get("input_sha256")
                for row in (report.get("research_window") or {}).get("sources", [])}
    result = []
    for row in (report.get("data_quality") or {}).get("sources", []):
        if row.get("channel") not in TRADE_CHANNELS:
            continue
        alias = row.get("alias")
        match = re.search(r"(?:^|/)inputs/([0-9a-f]{64})\.(?:data|parquet)$", str(row.get("path", "")).replace(chr(92), "/"))
        digests = [digest for digest in (row.get("input_sha256"), coverage.get(alias), match[1] if match else None) if digest]
        if not isinstance(alias, str) or not digests or any(not re.fullmatch(r"[0-9a-f]{64}", str(digest)) for digest in digests):
            raise BacktestError("MARKET_CHART_INPUT_IDENTITY_UNAVAILABLE")
        if len(set(digests)) != 1:
            raise BacktestError("MARKET_CHART_INPUT_IDENTITY_CONFLICT")
        result.append({"alias": alias, "channel": row["channel"], "sha256": digests[0],
                       **{key: scope.get(key) for key in ("venue", "product", "instrument")}})
    if len({row["alias"] for row in result}) != len(result):
        raise BacktestError("MARKET_CHART_SOURCE_AMBIGUOUS")
    return result


def replay_candles(report, window, step=None, *, source_alias=None, detailed=False):
    sources = replay_sources(report)
    if source_alias is not None:
        sources = [row for row in sources if row["alias"] == source_alias]
        if not sources:
            raise BacktestError("MARKET_CHART_SOURCE_NOT_IN_REPORT")
    if not sources:
        return None
    if len(sources) != 1:
        raise BacktestError("MARKET_CHART_SOURCE_AMBIGUOUS", "Choose one report-pinned market source; overlapping channels cannot be combined")
    source = sources[0]

    async def read(session):
        catalog = await session.call("list_datasets", {})
        candidates = []
        for dataset in catalog["datasets"]:
            binding = dataset.get("binding") or {}
            if (dataset.get("availability") in ("LOCAL_AVAILABLE", "CACHE_PRESENT")
                    and all(binding.get(key) == source[key] for key in ("venue", "product", "instrument", "channel", "alias"))):
                candidates.append(dataset)
        if not candidates:
            raise BacktestError("MARKET_CHART_PINNED_SOURCE_UNAVAILABLE")
        verified = []
        # Never trust a same-symbol catalog row. The existing facade verifies both
        # the original registered bytes AND the immutable replay snapshot hash.
        for dataset in candidates:
            try:
                page = await session.call("read_market_history", {"dataset_id": dataset["dataset_id"], "start_ns": 0,
                    "end_ns": window.get("as_of_ns") if window.get("as_of_ns") is not None else window["end_ns"],
                    "expected_sha256": source["sha256"], "limit": 1})
            except BacktestError as error:
                if error.code not in ("DATASET_SEAL_MISMATCH", "DATASET_UNREADABLE", "DATASET_NOT_CACHED"):
                    raise
            else:
                verified.append((dataset, page))
        if not verified:
            raise BacktestError("MARKET_CHART_PINNED_SOURCE_UNAVAILABLE")
        # Duplicate registrations of precisely identical bytes/binding are aliases,
        # not permission to silently choose between different economic sources.
        signatures = {json.dumps(dataset["binding"], sort_keys=True) for dataset, _ in verified}
        if len(signatures) != 1:
            raise BacktestError("MARKET_CHART_SOURCE_AMBIGUOUS")
        dataset, first = sorted(verified, key=lambda value: value[0]["dataset_id"])[0]
        projected = await chart_window_result(session, dataset["dataset_id"], window, step, source["sha256"],
                                              channel=source["channel"], binding=dataset["binding"])
        return projected if detailed else projected.series
    return run(read, timeout=180)


async def chart_window_result(session, dataset, window, step, expected=None, *, channel="TRADE", binding=None):
    try:
        cutoff = window.get("as_of_ns") if window.get("as_of_ns") is not None else window["end_ns"]
        bars = RecordedBars(step, channel=channel, binding=binding, start_ns=window["start_ns"],
                            end_ns=window["end_ns"], as_of_ns=cutoff)
    except (ValueError, TypeError, KeyError) as error:
        raise BacktestError("INVALID_MARKET_SERIES_WINDOW", str(error)) from error
    offset, source_digest, evidence = 0, None, None
    # Native history windows are AVAILABILITY windows. Read bounded full PIT ID
    # evidence (including source-time-outside rows), then apply source-time bounds
    # only in the pure layer. Otherwise a filtered-out ID could look like a gap.
    query_window = {"start_ns": 0, "end_ns": cutoff}
    while True:
        page = await session.call("read_market_history", {"dataset_id": dataset, **query_window, "offset": offset, "limit": 100,
                                  **({"expected_sha256": expected} if expected else {})})
        digest, quality = page.get("source_digest"), page.get("quality")
        if not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise BacktestError("MARKET_HISTORY_DIGEST_UNAVAILABLE")
        if source_digest is not None and source_digest != digest:
            raise BacktestError("DATASET_CHANGED")
        source_digest = digest
        if not isinstance(quality, dict) or not isinstance(quality.get("status"), str):
            raise BacktestError("MARKET_HISTORY_QUALITY_UNAVAILABLE")
        if any(quality.get(key, value) != value for key, value in (("channel", channel), ("alias", (binding or {}).get("alias"))) if value is not None):
            raise BacktestError("MARKET_SERIES_BINDING_MISMATCH")
        if page.get("visibility_clock", "available_at_ns") != "available_at_ns" or page.get("dataset_id", dataset) != dataset:
            raise BacktestError("MARKET_HISTORY_IDENTITY_CHANGED")
        current = json.dumps({key: page.get(key) for key in ("quality", "archive_quality", "total_events", "visibility_clock")}, sort_keys=True)
        if evidence is not None and evidence != current:
            raise BacktestError("MARKET_HISTORY_QUALITY_CHANGED")
        evidence = current
        rows = page.get("rows")
        if not isinstance(rows, list):
            raise BacktestError("MARKET_HISTORY_ROWS_INVALID")
        try:
            bars.observe_quality(quality)
            archive_quality = page.get("archive_quality")
            if isinstance(archive_quality, dict) and archive_quality.get("integrity") not in (None, "COMPLETE"):
                bars.observe_quality(archive_quality)
            for row in rows:
                bars.add(row)
        except (ValueError, KeyError, TypeError) as error:
            raise BacktestError(str(error)) from error
        after = page.get("next_offset")
        if after is None:
            try:
                return bars.result({"kind": "DATASET", "dataset_id": dataset, "binding": binding or {},
                                    "channel": channel, "input_sha256": expected, "source_digest": source_digest})
            except ValueError as error:
                raise BacktestError(str(error)) from error
        if type(after) is not int or not rows or after != offset + len(rows):
            raise BacktestError("MARKET_HISTORY_CURSOR_INVALID")
        offset = after


async def chart_window(session, dataset, window, step, expected=None):
    """Keep the v1 local TRADE/CandleSeries call signature."""
    return (await chart_window_result(session, dataset, window, step, expected)).series


def local_market_candles(scope, end_ns, step):
    async def read(session):
        catalog = await session.call("list_datasets", {})
        matches = [row for row in catalog["datasets"] if row["availability"] in ("LOCAL_AVAILABLE", "CACHE_PRESENT")
                   and row["binding"].get("channel") == "TRADE" and all(row["binding"].get(key) == value for key, value in scope.items())]
        if len(matches) != 1:
            return None
        dataset = matches[0]["dataset_id"]
        info = await session.call("get_dataset_quality", {"dataset_id": dataset})
        quality = info.get("quality", {})
        last = quality.get("last_available_at_ns")
        first = quality.get("first_available_at_ns")
        boundary = min(last, end_ns) if isinstance(last, int) and isinstance(end_ns, int) else last
        if not isinstance(boundary, int) or isinstance(first, int) and first > boundary:
            return None
        window = {"start_ns": max(0, boundary - step * 1_000_000 * 72 + 1), "end_ns": boundary}
        return await chart_window(session, dataset, window, step)
    return run(read, timeout=180)
