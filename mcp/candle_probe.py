"""Run the three Candle configurations through the official MCP SDK and native Myrmeon.

Optionally start the real Paper process chain using an existing loopback test PostgreSQL.
All case inputs and decisions are controlled fixtures. No Live endpoint is used.
"""
from __future__ import annotations

import argparse
import asyncio
import base64
import hashlib
import json
import os
import secrets
import subprocess
import sys
import time
from importlib.metadata import version
from pathlib import Path

from mcp import Client, StdioServerParameters
from product_probe import EXE, HERE, ROOT, save, setup


CASES = {
    "research-spot": {
        "label": "return",
        "horizon_events": 2,
        "optimizer": "sgd",
        "momentum": "0.35",
        "initialization": "zero",
        "learning_rate": "0.002",
        "batch_size": 1,
        "l2": "0.0004",
    },
    "candle-rff": {
        "label": "return",
        "horizon_events": 3,
        "optimizer": "sgd",
        "initialization": "zero",
        "learning_rate": "0.015",
        "l2": "0.04",
        "rff_features": 32,
        "rff_gamma": "0.7",
        "training": "window",
        "batch_size": 8,
        "min_samples": 16,
        "window_size": 96,
        "epochs": 24,
        "train_every_events": 24,
        "forgetting": "0.995",
        "seed": 42,
    },
    "candle-mlp": {
        "label": "direction",
        "horizon_ns": 55_000_000,
        "layers": [{"width": 10, "activation": "tanh"}, {"width": 6, "activation": "relu"}],
        "output": "sigmoid",
        "loss": "bce",
        "optimizer": "adamw",
        "weight_decay": "0.001",
        "learning_rate": "0.008",
        "batch_size": 4,
        "train_every_ns": 80_000_000,
        "seed": 97,
    },
}
BASELINE = "unrelated-spot"


def spec(name, binding, prices="best_bid"):
    def raw(port, field):
        return {"port": port, "source": {"kind": "SOURCE_FIELD", "alias": binding["alias"], "field": field}}

    def node(id_, component_id, parameters, inputs, semantic_version="1"):
        return dict(instance_id=id_, component_id=component_id, semantic_version=semantic_version,
                    parameters=parameters, inputs=inputs)

    def upstream(port, instance):
        return {"port": port, "source": {"kind": "UPSTREAM", "instance_id": instance, "port": "out"}}

    def compare(left, op, value):
        return {"kind": "COMPARE", "left": left, "op": op, "right": {"kind": "CONST", "value": value}}

    flat = compare({"kind": "BASE_FREE"}, "EQ", "0")
    instances = []
    if name in CASES:
        # feature.lag_return@2 is the bounded incremental decision material
        # (myrmeon-lag-decision/2: fixed logical-sequence leaves + Merkle root bound to the
        # window length/generation). The retired @1 material stays byte-compatible as
        # historical reference evidence, but the registry rejects @1 in new plans, so
        # probe composition must declare @2 or plan compilation fails closed Unsupported.
        instances = [
            node("lag-1", "feature.lag_return", {"lag": 1}, [raw("in", prices)],
                 semantic_version="2"),
            node("lag-4", "feature.lag_return", {"lag": 4}, [raw("in", prices)],
                 semantic_version="2"),
            node("forecast", "online.candle", CASES[name], [
                raw("sample", prices), raw("label", prices),
                upstream("f1", "lag-1"), upstream("f2", "lag-4"), raw("f3", "imbalance"),
            ]),
        ]
        threshold = "0.35" if name == "candle-mlp" else "-0.001" if name == "candle-rff" else "0"
        signal = compare({"kind": "COMPONENT", "instance_id": "forecast"}, "GT", threshold)
        condition = {"kind": "AND", "items": [flat, signal]}
    else:
        instances = [node("ema", "ema.standard", {"period": 3}, [raw("in", prices)])]
        condition = {"kind": "AND", "items": [flat, compare({"kind": "COMPONENT", "instance_id": "ema"}, "GT", "0")]}
    return {
        "strategy_id": name,
        "strategy_version": "candle-1",
        "execution_scope": {key: binding[key] for key in ("venue", "instrument", "product")},
        "source_bindings": [binding],
        "decision_triggers": [binding["channel"]],
        "order_deadline_ns": 2_000_000_000,
        "component_plan": {"plan_id": name, "max_nodes": 8, "max_depth": 4, "instances": instances, "edges": []},
        "program": {"schema": "myrmeon-strategy-ir/1", "rules": [{
            "id": "forecast-entry", "when": condition,
            "action": {"kind": "BUY_IOC", "cash_bps": 5, "price_offset_bps": 10},
        }]},
    }


async def call(client, tool, arguments):
    result = await client.call_tool(tool, arguments)
    document = result.structured_content
    if not document or result.is_error or document.get("ok") is not True:
        summary = (document or {}).get("validation", {}).get("errors") or document
        raise RuntimeError(f"{tool}: {json.dumps(summary, ensure_ascii=False)[:2600]}")
    return document


async def field(client, task, key):
    query = {"task_id": task, "field": key, "limit": 75_000}
    part = await call(client, "read_backtest_result", query)
    if "result" in part:
        return part["result"]
    sha = part["sha256"]
    contents = bytearray(base64.b64decode(part["base64"]))
    while part["next_offset"] is not None:
        part = await call(client, "read_backtest_result", {**query, "offset": part["next_offset"]})
        assert part["sha256"] == sha
        contents.extend(base64.b64decode(part["base64"]))
    assert hashlib.sha256(contents).hexdigest() == sha
    return json.loads(contents)


async def backtest(client, out):
    catalog = await call(client, "list_datasets", {})
    source = next(dataset for dataset in catalog["datasets"] if dataset["dataset_id"] == "synthetic-spot-600")
    binding = {**source["binding"], "required_fields": ["best_bid", "best_ask", "imbalance"]}
    reports = {}
    for name in (*CASES, BASELINE):
        request = (await call(client, "compose_strategy", spec(name, binding)))["request"]
        save(out / "examples" / f"{name}.json", spec(name, binding))
        submitted = await call(client, "submit_backtest", {
            "command_id": f"candle-history-{name}", "request": request, "target_id": "synthetic-spot",
            "datasets": [{"dataset_id": source["dataset_id"], "alias": binding["alias"]}],
        })
        task_id = submitted["task"]["task_id"]
        for _ in range(250):
            task = (await call(client, "get_task", {"task_id": task_id}))["task"]
            if task["state"] not in ("QUEUED", "RUNNING"):
                break
            await asyncio.sleep(.1)
        if task.get("outcome_status") != "COMPLETE":
            raise RuntimeError(f"{name} Backtest {task.get('outcome_status')}: {task.get('detail')}")
        report = {key: await field(client, task_id, key) for key in (
            "outcome", "market_events", "orders", "fills", "component_values", "component_calls",
            "manifest_digest", "economic_semantic_digest",
        )}
        if name in CASES:
            diag = (await field(client, task_id, "component_diagnostics"))["forecast"]
            assert diag["model_version"] > 0 and diag["numeric_errors"] == 0, diag
            assert diag["inferences_this_process"] > 0 and diag["min_label_delay_ns"] > 0, diag
            if name == "candle-mlp":
                assert diag["last_fit_layers_changed"] == [True, True, True], diag
            report["diagnostics"] = diag
        assert report["fills"] >= 1, report
        reports[name] = report
        save(out / "backtest-results.json", reports)
    return reports


def wire(path):
    # Controlled Binance-style depth data. Price and depth vary across multiple periods.
    start = int(time.time() * 1000)
    old_bid, old_ask = "100.00", "100.20"
    with path.open("w", encoding="utf-8") as stream:
        snapshot = {"lastUpdateId": 100, "bids": [[old_bid, "50"], ["99", "30"]],
                    "asks": [[old_ask, "50"], ["101", "30"]]}
        stream.write(json.dumps(snapshot) + "\n")
        for i in range(1, 2001):
            offset = ((i % 17) - 8) * 2 + (i % 7) - 3
            bid, ask = f"{100 + offset/100:.2f}", f"{100.20 + offset/100:.2f}"
            bids = [[bid, str(20 + i % 17)]] + ([[old_bid, "0"]] if old_bid != bid else [])
            asks = [[ask, str(21 + i % 12)]] + ([[old_ask, "0"]] if old_ask != ask else [])
            stream.write(json.dumps({
                "e": "depthUpdate", "E": start + i * 35, "s": "BTCUSDT",
                "U": 100 + i, "u": 100 + i, "b": bids, "a": asks,
            }) + "\n")
            old_bid, old_ask = bid, ask


def processes_stats(pids):
    if not pids:
        return {}
    if sys.platform == "linux":
        ticks_per_second = os.sysconf("SC_CLK_TCK")
        samples = {}
        for pid in pids:
            proc = Path("/proc") / str(pid)
            try:
                fields = (proc / "stat").read_text().rsplit(")", 1)[1].split()
                chosen = {"VmRSS": "WorkingSet64", "VmHWM": "PeakWorkingSet64"}
                memory = {}
                for line in (proc / "status").read_text().splitlines():
                    name, _, value = line.partition(":")
                    if name in chosen:
                        memory[chosen[name]] = int(value.split()[0]) * 1024
                samples[pid] = {"CPU": (int(fields[11]) + int(fields[12])) / ticks_per_second, **memory}
            except (FileNotFoundError, ProcessLookupError):
                continue
        return samples
    if os.name != "nt":
        return {}
    script = ("Get-Process -Id " + ",".join(str(pid) for pid in pids)
              + " -ErrorAction SilentlyContinue | Select-Object Id,CPU,WorkingSet64,PeakWorkingSet64"
              " | ConvertTo-Json -Compress")
    # Process ids come from the actual local Worker records.
    result = subprocess.run(["pwsh", "-NoProfile", "-Command", script], capture_output=True, timeout=8, check=True)
    if not result.stdout.strip():
        return {}
    samples = json.loads(result.stdout)
    if isinstance(samples, dict):
        samples = [samples]
    return {row["Id"]: {k: row[k] for k in ("CPU", "WorkingSet64", "PeakWorkingSet64")} for row in samples}


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


async def paper(client, out, uid, principal):
    market = await call(client, "get_market_snapshot", {"alias": "spot-book"})
    assert market["facts"], market
    binding = {**market["facts"][0]["binding"], "required_depth": 1,
               "required_fields": ["best_bid", "best_ask", "imbalance"]}
    status = await call(client, "status", {})
    generation = status["control"]["reply"]["auth_generation"]
    approvals = []
    workers = {}
    for name in (BASELINE, *CASES):
        strategy = await call(client, "compose_strategy", spec(name, binding))
        validation = strategy["validation"]
        digest = next(row["sha256"] for row in validation["digests"]["values"] if row["name"] == "manifest")
        reference = "candle-paper-" + secrets.token_hex(12)
        approvals.append({
            "approval_ref": reference, "scope": "deploy", "action": "submit_strategy_plan",
            "approved_by": "isolated-paper-test-operator", "mode": "PAPER", "principal": principal,
            "risk_domain": uid, "lane_scope": "binance-spot-BTCUSDT",
            "expires_at_ns": time.time_ns() + 300_000_000_000,
            "digest": validation["validation_digest"],
            "deadline_authorization": {
                "schema": "myrmeon-strategy-execution-authorization/1", "authorization_ref": "candle-paper-test",
                "strategy_id": name, "strategy_version": "candle-1", "manifest_digest": digest,
                "max_order_deadline_ns": 3_000_000_000, "auth_generation": generation,
            },
        })
        save(out / "approvals.json", {"schema": "myrmeon-mcp-approvals/1", "approvals": approvals})
        deployed = await call(client, "submit_strategy_plan", {
            "command_id": f"start-{name}", "request": strategy["request"], "approval_ref": reference,
        })
        live = (await call(client, "get_strategy_versions", {"strategy_id": name}))["strategies"][0]
        assert live["active"] and live["worker_ready"] and live["manifest_digest"] == digest, live
        run_dir = out / "service-status.paper-registry.workers" / validation["validation_digest"]
        workers[name] = (run_dir, read(run_dir / "ready.json")["pid"], deployed["task"]["task_id"], live)
    initial = processes_stats([pid for _, pid, _, _ in workers.values()])
    cpu_sample_start = time.monotonic()
    reports = {}
    for attempt in range(70):
        await asyncio.sleep(.15)
        ready = True
        for name, (run_dir, pid, task, live) in workers.items():
            traced = await call(client, "get_paper_strategy", {
                "strategy_id": name, "section": "decisions", "limit": 100, "strategy_version": "candle-1",
            })
            events = [row for row in traced["data"] if row.get("events_applied")]
            if not events or not (run_dir / "private-state.json").is_file():
                ready = False
                continue
            trace = events[-1]
            assert trace["pid"] == pid
            diag = trace.get("component_diagnostics", {}).get("forecast")
            if name in CASES and (not diag or diag["model_version"] == 0 or diag["inferences_this_process"] < 12):
                ready = False
                continue
            if name not in CASES and diag:
                raise AssertionError("non-Candle Worker used Candle")
            fills = (await call(client, "get_paper_strategy", {"strategy_id": name, "section": "fills"}))["data"]
            if not fills:
                ready = False
                continue
            try:
                checkpoint = (run_dir / "private-state.json").read_bytes()
            except (FileNotFoundError, PermissionError):
                # Windows can temporarily deny a read during atomic replacement.
                ready = False
                continue
            from myrmeon_worker_checkpoint import decode_checkpoint
            envelope, state_bytes = decode_checkpoint(checkpoint)
            worker_state = json.loads(state_bytes)
            report = {
                "pid": pid, "install_id": live["install_id"], "manifest_digest": live["manifest_digest"],
                "component_versions": live["component_versions"], "task": task, "latest_event": trace,
                "fill": fills[0], "checkpoint_cursor": envelope["accepted_cursor"],
                "checkpoint_bytes": len(checkpoint),
            }
            if diag:
                assert diag["numeric_errors"] == 0, diag
                assert diag["visible_labels"] > 0 and diag["min_label_delay_ns"] > 0, diag
                if name == "candle-mlp":
                    assert diag["last_fit_layers_changed"] == [True, True, True], diag
                model = next(row["state"] for row in worker_state["plan"]["instances"] if row["instance_id"] == "forecast")
                saved = json.loads(model["checkpoint"])
                assert saved["model"] and saved["pending"] and saved["cursors"]
                assert saved["model"]["optimizer_step"] > 0
                report.update(
                    diagnostic=diag, checkpoint_model_digest=saved["model_digest"],
                    checkpoint_pending_labels=len(saved["pending"]), checkpoint_rng=saved["rng"],
                    checkpoint_rff_coefficients=len(saved["projection"]["coefficients"]),
                    checkpoint_optimizer_arrays=[
                        len(saved["model"]["params"][0][key]) for key in ("first_moment", "second_moment")
                    ],
                )
            reports[name] = report
        save(out / "paper-results.json", reports)
        if ready:
            break
    assert set(reports) == set(workers), reports.keys()
    final = processes_stats([pid for _, pid, _, _ in workers.values()])
    cpu_sample_seconds = time.monotonic() - cpu_sample_start
    for report in reports.values():
        pid = report["pid"]
        report["process_before"] = initial.get(pid)
        report["process_after"] = final.get(pid)
        if pid in initial and pid in final:
            report["cpu_seconds_during_sample"] = final[pid]["CPU"] - initial[pid]["CPU"]
            report["cpu_sample_wall_seconds"] = cpu_sample_seconds

    # The independent baseline and RFF Worker must both consume a common source cut
    # while the RFF job exists and the production Worker uses non-blocking publication.
    sequences = {}
    for name in (BASELINE, "candle-rff"):
        run_dir = workers[name][0]
        trace_file = next((run_dir / "decisions").glob("*.jsonl"))
        with trace_file.open(encoding="utf-8") as source:
            observed = [json.loads(line) for line in source if line.endswith("\n")]
        sequences[name] = {
            row["cut_apply_sequence"] for row in observed
            if row.get("events_applied") and (name == BASELINE or
                row.get("component_diagnostics", {}).get("forecast", {}).get("background_pending"))
        }
    common = sorted(sequences[BASELINE] & sequences["candle-rff"])
    assert common, "no common native cut observed while RFF fit was pending"
    stopped = await call(client, "request_stop", {
        "command_id": "controlled-stop-rff", "strategy": "candle-rff", "reason": "isolated Paper proof",
    })
    assert stopped["strategy_stopped"]
    baseline = (await call(client, "get_strategy_versions", {"strategy_id": BASELINE}))["strategies"][0]
    assert baseline["active"]
    save(out / "paper-results.json", reports)
    save(out / "isolation.json", {
        "active_baseline_after_rff_stop": True, "distinct_pids": sorted(report["pid"] for report in reports.values()),
        "same_cut_sequences_during_rff_background_fit": common,
    })
    for name in (BASELINE, "research-spot", "candle-mlp"):
        await call(client, "request_stop", {
            "command_id": f"controlled-stop-{name}", "strategy": name, "reason": "isolated Paper proof",
        })
    return reports


async def main(args):
    args.bin_dir = args.bin_dir.resolve()
    out = args.out.resolve()
    principal = "controlled-strategy-manager"
    if args.pg_config:
        out, uid, principal = setup(args)
        service = read(out / "service.json")
        service["strategy_management"]["managed_strategies"] = [BASELINE, *CASES]
        service["allocations"] = [{"strategy": name, "asset": "USDT", "amount": "1000"}
                                  for name in (BASELINE, *CASES)]
        save(out / "service.json", service)
        wire(out / "wire.jsonl")
        reader = read(out / "reader.json")
        reader["interval_ms"] = 35
        save(out / "reader.json", reader)
    else:
        out.mkdir(parents=True, exist_ok=False)
        catalog = read(HERE / "research-catalog.json")
        for row in catalog["datasets"]:
            row["path"] = str((HERE / row["path"]).resolve())
        save(out / "catalog.json", catalog)
        save(out / "grants.json", {"schema": "myrmeon-mcp-grants/1", "principal": principal,
            "grants": [{"grant_id": "candle-probe", "scopes": ["research", "data"],
                        "expires_at_ns": time.time_ns() + 3_600_000_000_000}]})
    binaries = args.bin_dir
    examples = binaries / "examples"
    env = {
        key: os.environ[key] for key in ("TEMP", "TMP", "TMPDIR", "PYTHONPYCACHEPREFIX")
        if key in os.environ
    }
    env.update(
        PYTHONUTF8="1", CANDLE_NUM_THREADS="2", RAYON_NUM_THREADS="2",
        MYRMEON_MCP_PRINCIPAL=principal, MYRMEON_MCP_GRANT_FILE=str(out / "grants.json"),
        MYRMEON_MCP_STATE_DIR=str(out / "mcp-state"), MYRMEON_MCP_AUDIT_LOG=str(out / "audit.jsonl"),
        MYRMEON_MCP_RESEARCH_CATALOG=str(out / "catalog.json"),
        MYRMEON_MCP_CONTROL_BIN=str(binaries / f"myrmeon-control{EXE}"),
        MYRMEON_MCP_REPLAY_BIN=str(binaries / f"myrmeon-replay{EXE}"),
        MYRMEON_MCP_COMPONENTS_BIN=str(examples / f"list_components{EXE}"),
        MYRMEON_MCP_VALIDATOR_BIN=str(examples / f"validate_strategy_manifest{EXE}"),
        MYRMEON_MCP_LIFECYCLE_READY_WAIT_MS="10000",
    )
    if args.pg_config:
        env.update(MYRMEON_MCP_READER_BIN=str(binaries / f"myrmeon-reader{EXE}"),
                   MYRMEON_MCP_CONTROL_CONFIG=str(out / "control.json"),
                   MYRMEON_MCP_APPROVAL_FILE=str(out / "approvals.json"))
    params = StdioServerParameters(command=sys.executable, args=[str(HERE / "myrmeon_mcp_server.py")],
                                   cwd=str(ROOT), env=env)
    procs = []
    evidence = {"sdk": version("mcp"), "python": sys.version.split()[0]}
    try:
        with (out / "backtest-service.log").open("wb") as log:
            owner = subprocess.Popen([sys.executable, str(HERE / "myrmeon_mcp_server.py"), "--backtest-service"],
                                     stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                                     cwd=ROOT, env={**os.environ, **env})
        procs.append(owner)
        async with Client(params, mode="legacy", read_timeout_seconds=120) as client:
            for _ in range(80):
                if (await call(client, "get_local_activity", {}))["backtest_service"] == "ONLINE":
                    break
                if owner.poll() is not None:
                    raise RuntimeError(f"backtest service exited. See {out / 'backtest-service.log'}")
                await asyncio.sleep(.1)
            else:
                raise RuntimeError(f"backtest service did not start. See {out / 'backtest-service.log'}")
            catalog = await call(client, "list_components", {})
            model = next(component for component in catalog["components"] if component["component_id"] == "online.candle")
            assert model["parameters_schema"]["options"]["backend"] == ["cpu"]
            evidence["discovery"] = model
            if args.pg_config:
                for role, name in (("venue", "myrmeon-sim-venue"), ("journal", "myrmeon-journal"),
                                   ("service", "myrmeon-trading-service"), ("reader", "myrmeon-reader")):
                    with (out / f"{role}.log").open("wb") as log:
                        proc = subprocess.Popen([str(binaries / f"{name}{EXE}"), "--config", str(out / f"{role}.json")],
                                                stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                                                env={**os.environ, "CANDLE_NUM_THREADS": "2", "RAYON_NUM_THREADS": "2"})
                    procs.append(proc)
                    end = time.monotonic() + 20
                    while not (out / f"{role}-ready.json").is_file():
                        if proc.poll() is not None or time.monotonic() > end:
                            raise RuntimeError(f"{role} startup failed. See {out / f'{role}.log'}")
                        await asyncio.sleep(.05)
                await asyncio.sleep(.3)
                evidence["paper_cases"] = list(await paper(client, out, uid, principal))
            evidence["backtest_cases"] = list(await backtest(client, out))
    finally:
        for proc in reversed(procs):
            if proc.poll() is None:
                proc.terminate()
            try:
                proc.wait(3)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        save(out / "results.json", evidence)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--pg-config", type=Path)
    asyncio.run(main(parser.parse_args()))
