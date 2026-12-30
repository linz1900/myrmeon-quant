"""Verify the public entry points of a freshly extracted Windows x64 package."""
from __future__ import annotations

import argparse
import asyncio
import base64
from contextlib import contextmanager
from decimal import Decimal
from hashlib import file_digest, sha256
import json
import os
from pathlib import Path
from runpy import run_path
import secrets
import shutil
import subprocess
import sys
import time

from mcp import Client, StdioServerParameters

PROGRAM = Path(__file__).resolve().parents[1]
PRINCIPAL = "release-consumer"
diagnostics_module = run_path(str(Path(__file__).with_name("Test-Myrmeon.py")))
windows_job = diagnostics_module["windows_job"]
desktop_bridge = diagnostics_module["desktop_bridge"]


def load(path):
    return json.loads(path.read_bytes())


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2) + "\n", encoding="utf-8")


def digest(path):
    with path.open("rb") as stream:
        return file_digest(stream, "sha256").hexdigest()


def verify_package(manifest):
    for row in manifest["files"]:
        path = PROGRAM / row["path"]
        assert path.stat().st_size == row["size"] and digest(path) == row["sha256"], row["path"]
    names = {path.relative_to(PROGRAM).as_posix() for path in PROGRAM.rglob("*") if path.is_file()}
    expected = {"PACKAGE-MANIFEST.json", *(row["path"] for row in manifest["files"])}
    assert names == expected, {"added": sorted(names - expected), "missing": sorted(expected - names)}


def isolated_environment(sandbox):
    env = {key: value for key, value in os.environ.items()
           if not key.upper().startswith(("MYRMEON_", "PYTHON", "CARGO_", "RUST", "PG"))}
    for name, child in (("LOCALAPPDATA", "Local App Data"), ("APPDATA", "Roaming App Data"),
                        ("USERPROFILE", "Profile"), ("TEMP", "Temp"), ("TMP", "Temp")):
        directory = sandbox / child
        directory.mkdir(exist_ok=True)
        env[name] = str(directory)
    system32 = Path(os.environ["SystemRoot"]) / "System32"
    env.update(PATH=os.pathsep.join(map(str, (Path(sys.executable).parent, system32))),
               PYTHONUTF8="1", PYTHONDONTWRITEBYTECODE="1")
    for program in ("git", "cargo", "rustc"):
        assert not shutil.which(program, path=env["PATH"]), program
    return env


def powershell():
    return Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"


def literal(value):
    return "'" + str(value).replace("'", "''") + "'"


def launcher_environment(sandbox, config, data, env):
    setup = (f". {literal(PROGRAM / 'scripts/Use-Myrmeon.ps1')} -Initialize "
             f"-Python {literal(sys.executable)} -ConfigRoot {literal(config)} -DataRoot {literal(data)} -Principal {literal(PRINCIPAL)}")
    export = "import json, os; print(json.dumps(dict(os.environ)))"
    command = f"$ErrorActionPreference='Stop'; {setup}; {setup}; & {literal(sys.executable)} -c {literal(export)}"
    return json.loads(subprocess.check_output([powershell(), "-NoLogo", "-NoProfile", "-ExecutionPolicy", "Bypass",
                                               "-Command", command], env=env, cwd=sandbox, timeout=30))


def command(arguments, env, cwd, *, request=None, timeout=45):
    return subprocess.run(arguments, env=env, cwd=cwd, timeout=timeout, check=True,
                          input=None if request is None else json.dumps(request).encode(), stdout=subprocess.PIPE)


def product(*arguments, env, cwd, timeout=45):
    return json.loads(command([sys.executable, PROGRAM / "scripts/Myrmeon.py", *arguments], env, cwd,
                              timeout=timeout).stdout)


def server(env):
    return Client(StdioServerParameters(command=sys.executable, args=[str(PROGRAM / "src/myrmeon/runtime/mcp_server.py")],
                                       env=env, cwd=str(PROGRAM)), mode="legacy", read_timeout_seconds=35)


async def call(client, name, arguments=None, *, denied=None):
    reply = await client.call_tool(name, arguments or {})
    value = reply.structured_content or {}
    if denied is not None:
        assert reply.is_error and value.get("error") == denied, (name, value)
    else:
        assert not reply.is_error and value.get("ok") is True, (name, value)
    return value


@contextmanager
def restricted_research(sandbox, config, env):
    # Base session discovery is allowed. Test denial with an explicitly
    # restricted managed grant in the fresh sandbox, then restore its bytes.
    path = config / "grants.json"
    if (path.resolve() != sandbox.resolve() / "Consumer Config/grants.json"
            or Path(env["MYRMEON_MCP_GRANT_FILE"]).resolve() != path.resolve()):
        raise ValueError("unexpected release-check grant path")
    original = path.read_bytes()
    value = json.loads(original)
    assert value["principal"] == PRINCIPAL
    grant, = value["grants"]
    assert grant["grant_id"] == "ai-access" and set(grant["scopes"]) == {"research", "paper"}
    grant["scopes"] = []
    try:
        save(path, value)
        yield
    finally:
        path.write_bytes(original)


def stop(process):
    if process.poll() is None:
        process.terminate()
        process.wait(15)


def wait_until(observe, label, seconds=25):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            result = observe()
            if result:
                return result
        except (OSError, ValueError):
            pass
        time.sleep(.05)
    raise RuntimeError(f"Timed out waiting for {label}")


@contextmanager
def process(args, cwd, env, log, *, gated=False):
    with log.open("ab") as stream:
        child = subprocess.Popen(args, cwd=cwd, env=env, stdout=stream, stderr=subprocess.STDOUT,
                                 stdin=subprocess.PIPE if gated else subprocess.DEVNULL)
    try:
        yield child
    finally:
        if child.stdin:
            child.stdin.close()
        stop(child)


@contextmanager
def owned_process(arguments, sandbox, env, log):
    command = "& " + " ".join(map(literal, arguments))
    script = f"if ([Console]::ReadLine() -ne 'start') {{ exit 1 }}; {command}; exit $LASTEXITCODE"
    with windows_job() as (attach, terminate):
        with process([powershell(), "-NoLogo", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", script],
                     sandbox, env, log, gated=True) as child:
            attach(child)
            child.stdin.write(b"start\n")
            child.stdin.flush()
            try:
                yield child
            finally:
                terminate()
                child.wait(10)


async def wait_task(client, task_id, seconds=45):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        task = (await call(client, "get_task", {"task_id": task_id}))["task"]
        if task["state"] not in ("QUEUED", "RUNNING"):
            return task
        await asyncio.sleep(.05)
    raise RuntimeError(f"Backtest did not terminate: {task_id}")


async def report_field(client, task_id, field):
    result = bytearray()
    cursor = 0
    expected = None
    while cursor is not None:
        page = await call(client, "read_backtest_result", {"task_id": task_id, "field": field,
                                                          "offset": cursor, "limit": 1300})
        if "result" in page:
            assert not result
            return page["result"]
        if expected is None:
            expected = page["sha256"]
        assert expected == page["sha256"]
        result.extend(base64.b64decode(page["base64"]))
        cursor = page["next_offset"]
    assert sha256(result).hexdigest() == expected
    return json.loads(result)


async def submit_in_host(request, receipt):
    # The parent attaches this host to the Windows Job before it opens stdio.
    assert sys.stdin.buffer.read(1) == b"\n"
    async with server(dict(os.environ)) as client:
        submission = await call(client, "submit_backtest", load(request))
        task_id = submission["task"]["task_id"]
        task = (await call(client, "get_task", {"task_id": task_id}))["task"]
        assert task["state"] in ("QUEUED", "RUNNING"), task
        temp = receipt.with_suffix(".tmp")
        save(temp, task)
        temp.replace(receipt)
        await asyncio.Event().wait()


def submit_and_terminate_host(request, sandbox, evidence, env):
    request_path, receipt = sandbox / "job-request.json", sandbox / "job-receipt.json"
    save(request_path, request)
    with windows_job() as (attach, terminate):
        with process([sys.executable, __file__, "--submit-in-host", request_path, receipt], sandbox,
                     env, evidence / "backtest-mcp-host.log", gated=True) as child:
            attach(child)
            child.stdin.write(b"\n")
            child.stdin.flush()
            task = wait_until(lambda: load(receipt), "active backtest receipt from the MCP Job")
            terminate()
            assert child.wait(10) == 42
    return task


def postgres(config):
    import psycopg

    settings = load(config)["pg"]
    if settings["host"] not in ("127.0.0.1", "::1", "localhost") or settings["database"] == "postgres":
        raise ValueError("Choose a fresh disposable loopback PostgreSQL database")

    def connect():
        return psycopg.connect(host=settings["host"], port=settings["port"], dbname=settings["database"],
                               user=settings["user"], password=settings["password"], sslmode="disable", autocommit=True)

    with connect() as conn:
        assert conn.execute("select to_regnamespace('myrmeon_journal')").fetchone()[0] is None, "Choose a new test database"
        ddl = (PROGRAM / "sql/001-journal.sql").read_text(encoding="utf-8")
        for _ in range(2):
            conn.execute(ddl)
        assert conn.execute("select count(*) from myrmeon_journal.journal_streams").fetchone()[0] == 0
        version = conn.info.server_version
    return connect, version


async def storage_check(client, config, data):
    raw = data / "raw"
    save(config / "storage.json", {"roots": {"raw": str(raw)}})
    before = (await call(client, "get_storage_usage"))["storage"]["raw"]
    blob = b"controlled inventory sample"
    (raw / "inventory.txt").write_bytes(blob)
    after = (await call(client, "get_storage_usage"))["storage"]["raw"]
    assert before["files"] == 0 and before["bytes"] == 0 and before["retention_days"] is None
    assert after["files"] == 1 and after["bytes"] == len(blob) and after["net_growth_bytes_per_s"] > 0
    return {"files": after["files"], "bytes": after["bytes"], "positive_growth_observed": True, "retention_enabled": False}


def add_disconnect_dataset(catalog_path, submission):
    catalog = load(catalog_path)
    original = next(row for row in catalog["datasets"] if row["id"] == submission["datasets"][0]["dataset_id"])
    source = catalog_path.parent / original["path"]
    sample = [json.loads(line) for line in source.read_text(encoding="utf-8").splitlines()]
    path = catalog_path.parent / "disconnect-case.jsonl"
    # Extend the held final book, preserving the sample's two fills. The native
    # Replay has actual input to consume when the consumer Job is terminated.
    first = sample[-1]["ts_ns"]
    count = 12000
    with path.open("w", encoding="utf-8") as output:
        for row in sample:
            output.write(json.dumps(row) + "\n")
        for index in range(1, count + 1):
            output.write(json.dumps({**sample[-1], "ts_ns": first + index * 1_000_000_000}) + "\n")
    identity = digest(path)
    catalog["datasets"].append({**original, "id": "release-disconnect", "path": str(path), "sha256": identity})
    target = next(row for row in catalog["targets"] if row["id"] == submission["target_id"])
    target["max_events"] = count + len(sample) + 1
    save(catalog_path, catalog)
    selection = {**submission["datasets"][0], "dataset_id": "release-disconnect", "sha256": identity}
    return {**submission, "datasets": [selection]}, identity


async def research(sandbox, config, data, evidence, env):
    with restricted_research(sandbox, config, env):
        async with server(env) as client:
            discovered = {tool.name for tool in (await client.list_tools()).tools}
            assert discovered == run_path(str(PROGRAM / "mcp/myrmeon_mcp_policy.py"))["PUBLIC_TOOLS"]
            restricted = await call(client, "get_session_context")
            assert restricted["scopes"] == [] and restricted["research"] == "UNAUTHORIZED"
            await call(client, "list_datasets", denied="PERMISSION_DENIED")
    async with server(env) as client:
        empty = await call(client, "list_datasets")
        assert not empty["datasets"] and not empty["targets"] and not (await call(client, "list_backtest_runs"))["runs"]
        storage = await storage_check(client, config, data)
        components = await call(client, "list_components")
        registered = {(row["component_id"], row["semantic_version"]) for row in components["components"]}
        versions = {(row["component_id"], row["semantic_version"]) for row in components["component_versions"]}
        assert registered == versions and len(registered) == components["component_count"]
        assert ("online.candle", "1") in registered
    example = product("research-example", "--config-root", config, env=env, cwd=sandbox)
    catalog = Path(example["catalog"])
    assert catalog.resolve().is_relative_to(config) and not load(config / "research-catalog.json")["datasets"]
    env = {**env, "MYRMEON_MCP_RESEARCH_CATALOG": str(catalog)}
    sample_args = example["submit"]
    extended_args, extended_sha = add_disconnect_dataset(catalog, sample_args)
    sample = next(row for row in load(catalog)["datasets"] if row["id"] == sample_args["datasets"][0]["dataset_id"])
    input_path = catalog.parent / sample["path"]
    sample_sha = digest(input_path)
    async with server(env) as client:
        activity = await call(client, "get_local_activity")
        assert activity["backtest_service"] == "OFFLINE", activity
        dataset_id = sample["id"]
        source = await call(client, "get_dataset_quality", {"dataset_id": dataset_id})
        history = await call(client, "read_market_history", {"dataset_id": dataset_id, "limit": 1})
        assert len(history["rows"]) == 1, history
        prepared = await call(client, "prepare_backtest_data", {"dataset_ids": [dataset_id]})
        assert prepared["inputs"][0]["sha256"] == sample_sha, prepared
        planned = await call(client, "compose_strategy", example["compose"])
        request = planned["request"]
        validation = await call(client, "validate_strategy_manifest", {"request": request})
        assert validation["deterministic"]
        native_identity = request["manifest"]
        manifest_sha = next(row["sha256"] for row in validation["digests"]["values"]
                            if row["name"] == "manifest")
        submit = {**sample_args, "request": request, "command_id": "release-reference"}

    background_command = [sys.executable, PROGRAM / "scripts/Myrmeon.py", "backtest-service"]
    with owned_process(background_command, sandbox, env, evidence / "backtest-service.log") as supervisor:
        async with server(env) as client:
            for _ in range(200):
                if (await call(client, "get_local_activity"))["backtest_service"] == "ONLINE":
                    break
                assert supervisor.poll() is None, "Backtest service exited before readiness"
                await asyncio.sleep(.05)
            else:
                raise RuntimeError("Backtest service readiness did not become ONLINE")
            original_catalog = load(catalog)
            invalid_catalog = load(catalog)
            invalid_catalog["targets"][0]["risk"]["release_invalid_option"] = 1
            save(catalog, invalid_catalog)
            try:
                invalid = await call(client, "submit_backtest", {**submit, "command_id": "release-invalid-risk"},
                                     denied="INVALID_BACKTEST_CONFIG")
                assert "risk" in invalid["detail"] and "release_invalid_option" in invalid["detail"], invalid
            finally:
                save(catalog, original_catalog)
            task_id = (await call(client, "submit_backtest", submit))["task"]["task_id"]
            task = await wait_task(client, task_id)
            assert task["outcome_status"] == "COMPLETE", task
            fills = await report_field(client, task_id, "fills_log")
            ledger = await report_field(client, task_id, "ledger")
            window = await report_field(client, task_id, "research_window")
            assert len(fills) == 2 and fills[0]["side"] == "BUY" and fills[1]["side"] == "SELL", fills
            assert window["sources"][0]["input_sha256"] == sample_sha, window
            assert task["manifest_digest"] == manifest_sha, task
            profit = Decimal(ledger["strategies"][0]["net_realized_pnl"])
            assert [Decimal(item["price"]) for item in fills] == [100, 111] and profit == 11, (fills, profit)
            save(evidence / "backtest-report.json", {"fills": fills, "ledger": ledger, "research_window": window})
            shutil.copyfile(input_path, evidence / "backtest-controlled-input.jsonl")
        extended = {**extended_args, "request": request, "command_id": "release-disconnect"}
        interrupted = submit_and_terminate_host(extended, sandbox, evidence, env)
        assert supervisor.poll() is None
        async with server(env) as client:
            retained_id = interrupted["task_id"]
            retained = await wait_task(client, retained_id, seconds=90)
            assert retained["outcome_status"] == "COMPLETE", retained
            same = (await call(client, "submit_backtest", extended))["task"]
            assert same["task_id"] == retained_id and same["state"] == retained["state"], same
            observed = await report_field(client, retained_id, "research_window")
            assert observed["sources"][0]["input_sha256"] == extended_sha
            cancel_task = (await call(client, "submit_backtest", {**extended, "command_id": "release-cancelled"}))["task"]
            assert cancel_task["state"] == "QUEUED", cancel_task
            cancel_id = cancel_task["task_id"]
            await call(client, "cancel_backtest", {"command_id": "release-cancel-request", "task_id": cancel_id})
            cancelled = await wait_task(client, cancel_id)
            assert cancelled["state"] == "CANCELLED" and cancelled["outcome_status"] == "CANCELLED", cancelled
    async with server(env) as client:
        assert (await call(client, "get_local_activity"))["backtest_service"] == "OFFLINE"
        reread = (await call(client, "get_task", {"task_id": task_id}))["task"]
        listed = (await call(client, "list_backtest_runs", {"manifest_digest": manifest_sha}))["runs"]
        assert reread["outcome_status"] == "COMPLETE" and {row["task_id"] for row in listed} == {task_id, retained_id, cancel_id}
    return {"status": "PASS", "tool_count": len(discovered), "restricted_research_denied": True,
            "initial_catalog_and_runs_empty": True, "cpu_candle_registry": True, "storage": storage,
            "quality": source["quality"]["status"], "history_response_fields": sorted(history),
            "strategy_id": native_identity["strategy_id"], "strategy_version": native_identity["strategy_version"],
            "manifest_sha256": manifest_sha, "task_id": task_id, "input_sha256": sample_sha,
            "registered_component_count": len(registered), "native_configuration_refusal": invalid["detail"],
            "prices": [item["price"] for item in fills], "net_realized_quote": str(profit),
            "disconnected_task": {"task_id": retained_id, "state_before_job_termination": interrupted["state"],
                                  "outcome": retained["outcome_status"], "input_sha256": extended_sha,
                                  "idempotent_reconnect": True},
            "cancelled_task": {"task_id": cancel_id, "state": cancelled["state"], "reason": cancelled["outcome_reason"]},
            "completed_task_read_with_background_service_offline": True}


def prepare_lane(profile, sandbox, pg, env, configure, *prepare_options):
    spec_path = sandbox / f"{profile}.json"
    lane = sandbox / f"{profile} Lane"
    product("lane-example", "--profile", profile, "--output", spec_path, env=env, cwd=sandbox)
    spec = load(spec_path)
    spec["principal"] = PRINCIPAL
    configure(spec)
    save(spec_path, spec)
    prepared = product("prepare", "--spec", spec_path, "--pg-config", pg, "--lane", lane, *prepare_options,
                       env=env, cwd=sandbox)
    assert Path(prepared["lane"]) == lane
    return lane, prepared


def lane_status(lane, sandbox, env, launch_id=None):
    status = product("status", "--lane", lane, env=env, cwd=sandbox, timeout=10)
    if status.get("launch_id") == launch_id and launch_id is not None:
        return None
    if status["state"] in ("FAILED", "BLOCKED") and "control" not in status:
        raise RuntimeError(f"Native lane failed to become ready: {status}")
    return status if status["state"] in ("READY", "BLOCKED") and "control" in status else None


def lane_stop(lane, sandbox, env, command_id, *, reason="isolated release acceptance"):
    result = product("stop", "--lane", lane, "--command-id", command_id, "--reason", reason,
                     env=env, cwd=sandbox)
    assert result["durable_ack"] and result["memory_gate_closed"], result
    return result


def lane_shutdown(lane, sandbox, env, process):
    result = product("shutdown", "--lane", lane, env=env, cwd=sandbox)
    assert result["state"] == "EXITED" and process.wait(15) == 0, result
    return result


async def paper(sandbox, env, pg, connect, evidence, close_bridge):
    lane, prepared = prepare_lane("paper-spot", sandbox, pg, env, lambda _: None, "--delegate-paper-hours", "1")
    start = [sys.executable, PROGRAM / "scripts/Myrmeon.py", "start", "--lane", lane]
    paper_env = {**env, "MYRMEON_MCP_CONTROL_CONFIG": prepared["control_config"],
                 "MYRMEON_MCP_APPROVAL_FILE": prepared["approvals_file"]}
    spec = prepared["paper_compose"]
    identity = {"strategy_id": spec["strategy_id"]}
    fills_query = {**identity, "section": "fills"}
    risk_domain = prepared["risk_domain"]
    with owned_process(start, sandbox, env, evidence / "paper-launch.log") as supervisor:
        ready = wait_until(lambda: lane_status(lane, sandbox, env), "Paper lane readiness", seconds=45)
        assert ready["state"] == "READY"
        close_bridge()
        assert supervisor.poll() is None
        async with server(paper_env) as client:
            for _ in range(100):
                market = await call(client, "get_market_snapshot", {"alias": spec["source_bindings"][0]["alias"]})
                if market["facts"]:
                    break
                await asyncio.sleep(.1)
            assert market["facts"], market
            assert market["facts"][0]["source_sequence"] > 0
            planned = await call(client, "compose_strategy", spec)
            validation = planned["validation"]
            manifest_sha = next(row["sha256"] for row in validation["digests"]["values"] if row["name"] == "manifest")
            submitted = await call(client, "submit_strategy_plan", {"request": planned["request"],
                                   "command_id": "release-install-paper"})
            task_id = submitted["task"]["task_id"]
            version = (await call(client, "get_strategy_versions", identity))["strategies"][0]
            assert version["active"] and version["worker_ready"] and version["manifest_digest"] == manifest_sha, version
        # Close and reopen the MCP transport while the original native lane remains up.
        async with server(paper_env) as client:
            live = (await call(client, "get_strategy_versions", identity))["strategies"][0]
            assert live["active"] and live["install_id"] == version["install_id"], live
            for _ in range(140):
                fills = (await call(client, "get_paper_strategy", fills_query))["data"]
                if fills:
                    break
                await asyncio.sleep(.1)
            assert len(fills) == 1 and Decimal(fills[0]["qty"]) == 1, fills
            stop_args = {"strategy": identity["strategy_id"], "reason": "consumer acceptance"}
            scoped = await call(client, "request_stop", stop_args)
            repeated = await call(client, "request_stop", stop_args)
            assert scoped["reply"]["durable_ack"] and scoped["strategy_stopped"], scoped
            assert repeated["idempotent_replay"] and repeated["command_id"] == scoped["command_id"], repeated
        # This is the planned mid-probe restart. An emergency STOP is sticky
        # across owners and cannot be reissued as the next writer's drain receipt.
        stopped = lane_stop(lane, sandbox, env, "release-paper-lane-stop",
                            reason="maintenance-upgrade-release-acceptance")
        lane_shutdown(lane, sandbox, env, supervisor)
    persisted = wait_until(lambda: journal_fills(connect, risk_domain), "the PostgreSQL FILL_APPLIED row")
    assert len(persisted) == 1 and Decimal(persisted[0]["payload"]["report"]["qty"]) == 1, persisted
    with owned_process(start, sandbox, env, evidence / "paper-restart.log") as supervisor:
        restored = wait_until(lambda: lane_status(lane, sandbox, env, ready["launch_id"]),
                              "Paper lane restart", seconds=45)
        control = restored["control"]
        assert control["economic_restore_complete"] and control["stopped"] and control["gateway_stopped"], control
        assert control["fills"] == len(fills) and control["restore_epoch"] > ready["control"]["restore_epoch"], control
        async with server(paper_env) as client:
            reconnected = (await call(client, "get_task", {"task_id": task_id}))["task"]
            assert reconnected["task_id"] == task_id
            retained = (await call(client, "get_paper_strategy", fills_query))["data"]
            assert retained == fills, retained
        # A restored STOP fences trading. Shutdown also needs a receipt for this boot.
        assert control["effective_stop_command_id"] == stopped["command_id"] and control["journal_stop_durable"], control
        assert control["gateway_sent"] == 0, control
        restarted_stop = lane_stop(lane, sandbox, env, "release-paper-restart-stop")
        assert restarted_stop["command_id"] != stopped["command_id"] and restarted_stop["gateway_stopped"]
        lane_shutdown(lane, sandbox, env, supervisor)
    result = {"status": "PASS", "scope": prepared["scope"], "worker_ready": True,
              "worker_manifest_sha256": manifest_sha, "install_id": version["install_id"], "task_id": task_id,
              "reader_source_sequence": market["facts"][0]["source_sequence"], "fills": fills,
              "postgres_fill_count": len(persisted), "scoped_stop_durable": True, "lane_stop_durable": stopped["durable_ack"],
              "bridge_closed_before_installation": True, "mcp_reconnected_to_same_installation": True,
              "restored_stopped": True, "restore_epoch": control["restore_epoch"],
              "restart_gateway_sent": control["gateway_sent"], "restart_stop_durable": restarted_stop["durable_ack"],
              "first_stop_reason": stopped["reason"], "restart_stop_reason": restarted_stop["reason"]}
    save(evidence / "paper-results.json", result)
    return result


def journal_fills(connect, domain):
    with connect() as conn:
        rows = conn.execute("select payload from myrmeon_journal.journal_events where stream_id=%s order by epoch,sequence",
                            (f"domain:{domain}",)).fetchall()
    events = [json.loads(raw) if isinstance(raw, (str, bytes)) else raw for raw, in rows]
    return [event for event in events if event["type"] == "FILL_APPLIED"]


async def controlled_live(sandbox, pg, connect, env, evidence):
    sys.dont_write_bytecode = True
    signed_account_peer = run_path(str(Path(__file__).with_name("myrmeon_release_fixture.py")))["signed_account_peer"]

    account = "release-controlled-spot"
    credentials = {name: "fixture-" + secrets.token_hex(18) for name in ("api_key", "hmac_secret")}
    control = PROGRAM / "bin/myrmeon-control.exe"
    vault = Path(env["LOCALAPPDATA"]) / "Myrmeon-credentials"
    request = await native_spot_request(env, controlled=True)
    strategy_id = request["manifest"]["strategy_id"]
    request_path = sandbox / "controlled-worker-request.json"
    save(request_path, request)

    def credential(action, request=None, refusal=None):
        result = subprocess.run([control, "credentials", action], input=json.dumps(request).encode() if request else b"",
                                env=env, cwd=sandbox, capture_output=True, timeout=20)
        for secret in credentials.values():
            assert secret.encode() not in result.stdout + result.stderr
        if refusal:
            assert result.returncode != 0 and refusal.encode() in result.stderr, result.stderr.decode(errors="replace")
        else:
            assert result.returncode == 0, result.stderr.decode(errors="replace")
            return json.loads(result.stdout)

    with signed_account_peer(sandbox, credentials) as (address, ca, requests):
        def configure(spec):
            spec["service"]["domain"]["account"] = account
            spec["service"]["venue"].update(addr=address, ca_der=str(ca), credential_ref=account)
            spec["service"]["allocations"] = [{"strategy": strategy_id, "asset": "USDT", "amount": "500"}]
            spec["worker_request"] = str(request_path)
            spec["live_grant"] = {"authorization_ref": "isolated-controlled-release", "auth_generation": 1,
                                  "max_order_deadline_ns": 2_000_000_000}

        lane, prepared = prepare_lane("controlled-binance-spot", sandbox, pg, env, configure)
        start = [sys.executable, PROGRAM / "scripts/Myrmeon.py", "start", "--lane", lane]
        with owned_process(start, sandbox, env, evidence / "live-missing-credential.log") as supervisor:
            assert supervisor.wait(40) != 0
            denied = product("status", "--lane", lane, env=env, cwd=sandbox)
            assert denied["state"] == "FAILED" and not requests and "control" not in denied, denied
            assert not Path(prepared["ready_file"]).is_file(), denied
            assert "CREDENTIAL_LOAD_OR_BINDING_REFUSED" in (lane / "service-status.faults.jsonl").read_text(encoding="utf-8")
        assert credential("status")["accounts"] == []
        credential("apply", {"action": "put", "account_id": account, "expected_revision": 0,
                             "command_id": "release-controlled-credential", "venue": "binance", "product": "SPOT",
                             "environment": "LIVE_CONTROLLED", "account_scope": "7819", "signature_type": "HMAC_SHA256",
                             "credentials": credentials})
        credential("verify", {"account_id": account, "expected_revision": 1}, refusal="LIVE_ACCOUNT_REQUIRED")
        credential("authorize-live", {"account_id": account, "expected_revision": 1,
                                      "service_config": str(lane / "service.json")}, refusal="LIVE_CONFIG_REQUIRED")
        assert not requests
        review_account = account + "-live-review"
        credential("apply", {"action": "put", "account_id": review_account, "expected_revision": 0,
                             "command_id": "release-live-review-credential", "venue": "binance", "product": "SPOT",
                             "environment": "LIVE", "account_scope": "7819", "signature_type": "HMAC_SHA256",
                             "credentials": credentials})
        inspect = await live_authorization_refusal(sandbox, pg, env, review_account)
        with owned_process(start, sandbox, env, evidence / "live-controlled.log") as supervisor:
            ready = wait_until(lambda: lane_status(lane, sandbox, env, denied["launch_id"]),
                               "the local signed account lane", seconds=45)
            assert ready["state"] == "READY" and ready["control"]["mode"] == "LIVE_CONTROLLED", ready
            assert ready["control"]["restore_epoch"] == 1 and ready["control"]["economic_restore_complete"], ready
            assert ready["control"]["journal"]["stream_id"] == "domain:" + prepared["risk_domain"], ready
            status = credential("status")
            local_account = next(row for row in status["accounts"] if row["account_id"] == account)
            assert status["at_rest"] == "USER_DPAPI" and local_account["verification"] == "CONTROLLED_ACCOUNT_VERIFIED"
            assert local_account["revision"] == 1 and not local_account["live_enabled"], local_account
            persisted = wait_until(lambda: journal_fills(connect, prepared["risk_domain"]), "controlled venue's durable fill")
            lane_stop(lane, sandbox, env, "release-controlled-live-stop")
            lane_shutdown(lane, sandbox, env, supervisor)
        assert all(row["signature_verified"] and row["tls"] and row["response_status"] == 200 for row in requests), requests
        submissions = [row for row in requests if row["method"] == "POST"]
        assert len(submissions) == len(persisted) == 1 and submissions[0]["path"] == "/api/v3/order", requests
        response = submissions[0]["response"]
        venue_fill = response["fills"][0]
        journal_fill = persisted[0]["payload"]["report"]
        assert journal_fill["client_order_id"] == response["clientOrderId"]
        assert journal_fill["venue_order_id"] == str(response["orderId"])
        assert journal_fill["native_trade_id"] == str(venue_fill["tradeId"])
        assert Decimal(journal_fill["price"]) == Decimal(venue_fill["price"]) == 101
        assert Decimal(journal_fill["qty"]) == Decimal(venue_fill["qty"]) == 1
        assert Decimal(journal_fill["fee"]) == Decimal(venue_fill["commission"])
        assert journal_fill["fee_asset"] == venue_fill["commissionAsset"]
    paths = [path for path in vault.rglob("*") if path.is_file()]
    assert paths and all(secret.encode() not in path.read_bytes() for secret in credentials.values() for path in paths)
    result = {"status": "PASS", "account_read": local_account["verification"], "vault": "USER_DPAPI",
              "credential_cleartext_absent": True, "unprovisioned_lane_refused_before_network": True,
              "controlled_credential_refused_for_live_account_read": True,
              "controlled_lane_refused_for_live_send_authorization": True,
              "live_inspection_and_authorization_refusal": inspect,
              "first_successful_start_same_lane_after_credential_refusal": {"restore_epoch": 1, "journal_stream": ready["control"]["journal"]["stream_id"]},
              "real_live_orders": 0, "controlled_peer_records": requests, "controlled_journal_fill": journal_fill}
    save(evidence / "controlled-live-results.json", result)
    return result


async def native_spot_request(env, *, controlled):
    market = {"venue": "binance", "product": "SPOT", "instrument": "BTCUSDT"}
    source = {"schema": "myrmeon-source-binding/1", "alias": "spot-book", **market,
              "venue": "binance-spot", "channel": "BOOK_DELTA", "schema_version": "binance-spot-wire/1",
              "required_fields": ["bids", "asks"], "required_depth": 1, "freshness_ns": 0,
              "authorized_scope": "data:controlled:read" if controlled else "data:public:binance-spot"}
    strategy_id = "release-controlled-ioc" if controlled else "release-live-inspection"
    # The LIVE review needs a pinned IOC program. Keep its predicate permanently false (1 == 0).
    left = {"kind": "BASE_FREE"} if controlled else {"kind": "CONST", "value": "1"}
    rules = [{"id": "buy", "when": {"kind": "COMPARE", "left": left, "op": "EQ",
              "right": {"kind": "CONST", "value": "0"}}, "action": {"kind": "TARGET_POSITION_IOC",
              "price_offset_bps": 0, "quantity": {"kind": "CONST", "value": "1"}}}]
    async with server(env) as client:
        language = await call(client, "get_strategy_language")
        planned = await call(client, "compose_strategy", {
            "strategy_id": strategy_id, "strategy_version": "v1", "execution_scope": market,
            "component_plan": language["empty_plan"], "source_bindings": [source],
            "decision_triggers": ["BOOK_DELTA"], "order_deadline_ns": 2_000_000_000, "native_ioc": not controlled,
            "program": {"schema": "myrmeon-strategy-ir/1", "rules": rules}})
    assert planned["validation"]["ok"], planned
    return planned["request"]


async def live_authorization_refusal(sandbox, pg, env, account):
    request = await native_spot_request(env, controlled=False)
    strategy_id = request["manifest"]["strategy_id"]
    compose_path, request_path = sandbox / "live-compose.json", sandbox / "live-request.json"
    save(compose_path, request)
    product("live-request", "--input", compose_path, "--output", request_path, env=env, cwd=sandbox)

    def configure(spec):
        service = spec["service"]
        service["domain"]["account"] = account
        service["venue"]["credential_ref"] = account
        service["balances"]["USDT"] = "500"
        service["allocations"] = [{"strategy": strategy_id, "asset": "USDT", "amount": "500"}]
        service["capital"]["cap"] = "500"
        service["limits"].update(max_order_notional="200", max_in_flight_notional="400", max_open_orders=4)
        spec["worker_request"] = str(request_path)

    lane, _ = prepare_lane("live-binance-spot", sandbox, pg, env, configure)
    inspected = product("live-inspect", "--lane", lane, env=env, cwd=sandbox)
    binding = inspected["lane"]
    assert binding["mode"] == "LIVE" and binding["account_id"] == account and len(binding["lane_sha256"]) == 64
    assert inspected["worker"]["strategy_id"] == strategy_id
    rejected = subprocess.run([sys.executable, PROGRAM / "scripts/Myrmeon.py", "live-authorize", "--lane", lane,
                               "--reviewed-sha256", binding["lane_sha256"]], env=env, cwd=sandbox, capture_output=True, timeout=30)
    assert rejected.returncode and b"LIVE_ACCOUNT_READ_VERIFICATION_REQUIRED" in rejected.stderr, rejected.stderr.decode(errors="replace")
    assert load(lane / "live-review.json") == inspected
    return {"inspected_lane_sha256": binding["lane_sha256"], "inspected_strategy": strategy_id,
            "authorization_rejection": "LIVE_ACCOUNT_READ_VERIFICATION_REQUIRED", "live_service_started": False}


async def verify(sandbox, evidence, pg):
    from contextlib import ExitStack

    manifest = load(PROGRAM / "PACKAGE-MANIFEST.json")
    verify_package(manifest)
    env = isolated_environment(sandbox)
    config, data = sandbox / "Consumer Config", sandbox / "Consumer Data"
    env = launcher_environment(sandbox, config, data, env)
    diagnostics = json.loads(command([sys.executable, PROGRAM / "scripts/Test-Myrmeon.py"],
                                     env, sandbox, timeout=90).stdout)
    activity = diagnostics["activity"]
    assert diagnostics["desktop"]["hello"] and activity["ok"] and activity["parent_ready"]
    assert activity["principal"] == PRINCIPAL and set(activity["scopes"]) == {"research", "paper"}
    assert Path(activity["program_root"]).resolve() == PROGRAM and Path(activity["data_root"]).resolve() == data
    save(evidence / "first-start-diagnostics.json", diagnostics)
    with ExitStack() as bridge:
        restarted = bridge.enter_context(desktop_bridge(PROGRAM, env))
        researched = await research(sandbox, config, data, evidence, env)
        paper_result = live_result = {"status": "SKIPPED_NO_EXPLICIT_DISPOSABLE_DATABASE"}
        version = None
        if pg:
            connect, version = postgres(pg)
            paper_result = await paper(sandbox, env, pg, connect, evidence, bridge.close)
            live_result = await controlled_live(sandbox, pg, connect, env, evidence)
    verify_package(manifest)
    assert diagnostics["tool_count"] == researched["tool_count"]
    save(evidence / "consumer-result.json", {
        "status": "PASS" if pg else "PARTIAL", "source_commit": manifest["source_commit"],
        "package_manifest_sha256": digest(PROGRAM / "PACKAGE-MANIFEST.json"), "package_hashes_unchanged": True,
        "python": sys.version.split()[0], "consumer_path_excluded_git_cargo_rustc": True,
        "operator_config_initialized_twice": True, "postgres_server_version_num": version, "research": researched,
        "desktop": {"first_start": diagnostics["desktop"], "restart": restarted, "window_tested": False},
        "paper": paper_result, "live_controlled": live_result, "external_venue_requests": False,
    })


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sandbox", type=Path, help="new isolated consumer state directory outside the package")
    parser.add_argument("--evidence", type=Path, help="evidence directory outside the package")
    parser.add_argument("--paper-pg-config", type=Path, help="fresh disposable loopback PostgreSQL test Journal configuration")
    parser.add_argument("--submit-in-host", nargs=2, type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.submit_in_host:
        asyncio.run(submit_in_host(*args.submit_in_host))
        return
    if not __debug__:
        parser.error("verification requires Python assertions")
    if os.name != "nt" or sys.version_info[:2] != (3, 12) or sys.maxsize <= 2**32:
        parser.error("use the locked Windows x64 CPython 3.12 environment")
    if not args.sandbox or not args.evidence:
        parser.error("both --sandbox and --evidence are required")
    sandbox, evidence = args.sandbox.resolve(), args.evidence.resolve()
    if any(path.is_relative_to(PROGRAM) for path in (sandbox, evidence)) or evidence.is_relative_to(sandbox):
        parser.error("choose separate sandbox and evidence directories outside the package")
    sandbox.mkdir(parents=True)
    evidence.mkdir(parents=True, exist_ok=True)
    asyncio.run(verify(sandbox, evidence, args.paper_pg_config.resolve() if args.paper_pg_config else None))


if __name__ == "__main__":
    main()
