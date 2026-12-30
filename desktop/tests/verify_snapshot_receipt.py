"""One-point synthetic Replay with in-process MCP. No Supervisor, user state or network."""
import argparse
import asyncio
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
from unittest.mock import patch

SOURCE = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(SOURCE / "desktop/bridge"), str(SOURCE / "tools/research/polymarket")]


def check(root, binaries):
    def binary(name):
        path = binaries / (name + (".exe" if os.name == "nt" else ""))
        return path if path.is_file() else binaries / "examples" / path.name

    catalog = root / "catalog.json"
    catalog.write_text('{"schema":"myrmeon-research-catalog/1","datasets":[],"targets":[]}', encoding="utf-8")
    os.environ.update(
        MYRMEON_DESKTOP_STATE=str(root / "desktop"), MYRMEON_DATA_ROOT=str(root),
        MYRMEON_MCP_STATE_DIR=str(root / "ledger"), MYRMEON_MCP_AUDIT_LOG=str(root / "audit.jsonl"),
        MYRMEON_MCP_RESEARCH_CATALOG=str(catalog), MYRMEON_MCP_PRINCIPAL="isolated-snapshot",
        MYRMEON_MCP_COMPONENTS_BIN=str(binary("list_components")),
        MYRMEON_MCP_VALIDATOR_BIN=str(binary("validate_strategy_manifest")),
        MYRMEON_MCP_REPLAY_BIN=str(binary("myrmeon-replay")),
        MYRMEON_MCP_CONTROL_BIN=str(binary("myrmeon-control")),
        MYRMEON_MCP_GRANT_FILE=str(root / "unused-grants.json"),
        MYRMEON_MCP_CONTROL_CONFIG=str(root / "unused-control.json"),
        MYRMEON_MCP_APPROVAL_FILE=str(root / "unused-approvals.json"),
        MYRMEON_MCP_STRATEGY_STATE_DIR=str(root / "unused-strategies"),
    )
    import workbench_bridge as desktop
    import backtest_client as reports
    import myrmeon_mcp_server as server
    from myrmeon_mcp_schema import validate
    from import_external import independent_snapshots

    facade = server.ManagementFacade(local_workbench=True)
    facade._authorize = lambda *args: {"granted_scopes": ["research", "data"], "expires_at_ns": None}
    facade._ensure_backtest_service = lambda: None
    scope = dict(venue="polymarket", product="PREDICTION_CLAIM", instrument="pm." + "a"*64)
    binding = dict(schema="myrmeon-source-binding/1", alias="book", **scope, channel="BOOK_SNAPSHOT",
                   authorized_scope="data:controlled:read", schema_version="fixture/1", freshness_ns=0,
                   required_depth=1, required_fields=["bids", "asks"])
    point = 1_700_000_000_000_000_123
    events, rejected = independent_snapshots([dict(event_type="book", exchange_ns=point-1, received_ns=point,
        sequence=1, bids=[dict(price="0.48", size="5")], asks=[dict(price="0.49", size="5")])], binding)
    assert len(events) == 1 and not rejected
    folder = facade.principal_state / "prediction-captures" / "single"
    folder.mkdir(parents=True)
    data = (desktop.canonical_json(events[0]) + "\n").encode()
    (folder / "book.jsonl").write_bytes(data)
    item = dict(path="book.jsonl", sha256=hashlib.sha256(data).hexdigest(), binding=binding,
                feed=dict(format="NORMALIZED_MARKET_EVENT_JSONL", provenance=events[0]["provenance"],
                          rules_version=events[0]["rules_version"]))
    segment = dict(id="one", status="SNAPSHOT_ONLY", start_ns=point, end_ns=point,
                   channels={"BOOK_SNAPSHOT": 1}, datasets=[item])
    report = dict(market_id="123", captures=[dict(outcome="yes", segments=[segment])])
    (folder / "capture-result.json").write_text(json.dumps(report), encoding="utf-8")

    class Client:
        class BacktestError(Exception):
            pass

        @staticmethod
        def request(tool, args, timeout=0):
            validate(server.SCHEMAS[tool], args)
            result = server._dispatch(facade, tool, args).structured_content
            assert result["ok"], (tool, result)
            return result

        async def call(self, tool, args):
            return self.request(tool, args)

        def submit(self, args):
            self.reply = self.request("submit_backtest", args)
            raise TimeoutError("reply lost after durable task creation")

    client = Client()
    with patch.object(desktop, "researcher", return_value=client):
        segments = desktop.research_experiments(dict(action="segments", input=dict(capture_id="single")))
        key = segments["segments"][0]["segment_key"]

        def select(delay):
            return desktop.research_experiments(dict(action="select", input=dict(
                capture_id="single", segment_key=key, freshness_ns="999", send_delay_ns=str(delay))))

        selected = select(0)
        assert selected["window"] == dict(start_ns=str(point), end_ns=str(point))
        assert selected["source_bindings"][0]["freshness_ns"] == 0
        assert selected["coverage"]["points"]["arrival_ns"]["book"] == "BOOK_VISIBLE"
        assert select(1)["coverage"]["points"]["arrival_ns"]["book"] == "OUTSIDE_WINDOW"
        target = desktop.research_target_register(dict(target_id="prediction", execution_scope=scope,
            base=scope["instrument"], quote="pUSD", capital="100", fee_bps=0))
        strategy = desktop.research_strategy_compose(dict(definition=dict(
            strategy_id="observe", strategy_version="v1", execution_scope=scope,
            order_deadline_ns=2_000_000_000, source_bindings=selected["source_bindings"],
            decision_triggers=["BOOK_SNAPSHOT"],
            component_plan=dict(plan_id="raw", instances=[], edges=[], max_nodes=8, max_depth=4),
            program=dict(schema="myrmeon-strategy-ir/1", rules=[
                dict(id="observe", when=dict(kind="ALWAYS"), action=dict(kind="NO_ORDER"))]))))
        submit = dict(strategy_ref=strategy["strategy_ref"], target_id=target["target_id"],
                      initial_capital="100", datasets=selected["datasets"], window=selected["window"],
                      send_delay_ns="0")
        command = desktop.research_reserve(dict(submit=submit))["command_id"]
        params = dict(command_id=command, submit=submit)
        record = desktop.research_submit(params)
        assert record["state"] == "UNKNOWN", record
        assert desktop._matching_task(client.reply["task"], command)
        recovered = desktop.research_activity(dict(command_id=command))
        assert recovered["state"] == "ACCEPTED" and recovered["task_id"] == client.reply["task"]["task_id"]
        assert desktop.research_submit(params) == recovered
        task, = list(facade.ledger.iter_tasks())
        assert task["command_id"] == command and task["task_id"] == recovered["task_id"]
        # Use the queued task's own report path. The fixture stands in for Supervisor launch.
        path = Path(task["result_path"])
        path.parent.mkdir(parents=True, exist_ok=True)
        task = facade.ledger.update_task(task["task_id"], state="RUNNING")
        run = facade.bridge.run_json(facade.bridge.replay_bin, [
            "--config", task["config"], "--out", str(path)], label="one-point Replay")
        replay = run["json"]
        assert replay["outcome"]["status"] == "COMPLETE" and replay["orders"] == replay["fills"] == 0
        raw = path.read_bytes()
        digest = hashlib.sha256(raw).hexdigest()
        server.BacktestService(facade).finish(task, run["exit_code"])
        query = {"task_id": task["task_id"]}
        with patch.object(desktop, "researcher", return_value=reports), patch.object(
                reports, "run", lambda callback, timeout: asyncio.run(callback(client))):
            projection = desktop.research_report(query)
            assert projection["task"]["report_identity"] == "PINNED"
            assert projection["task"]["report_sha256"] == projection["report"]["report_sha256"] == digest
            assert projection["task"]["report_size_bytes"] == len(raw)
            path.write_bytes(raw + b" ")
            try:
                desktop.research_report(query)
            except server.BridgeError as error:
                assert error.code == "NATIVE_REPORT_CHANGED", error
            else:
                raise AssertionError("changed report inherited the completed task")
            path.write_bytes(raw)
            assert desktop.research_report(query)["report"]["report_sha256"] == digest

        def invalid_native(config, expected):
            path = root / "invalid.json"
            raw = desktop.canonical_json(config).encode()
            path.write_bytes(raw)
            try:
                facade.bridge.validate_backtest_config(path, hashlib.sha256(raw).hexdigest())
            except server.BridgeError as error:
                assert error.code == "INVALID_BACKTEST_CONFIG" and expected in error.detail, error
            else:
                raise AssertionError("invalid native configuration accepted")

        config = json.loads(Path(task["config"]).read_text(encoding="utf-8"))
        for window in (dict(start_ns=point, end_ns=point-1),
                       dict(start_ns=point, end_ns=point, warmup_start_ns=point+1)):
            try:
                facade.product.experiment(dict(submit, window=window), facade.ledger)
            except server.BridgeError as error:
                assert error.code == "INVALID_WINDOW", error
            else:
                raise AssertionError("invalid MCP window accepted")
            invalid_native(dict(config, research_window=window), "warmup_start_ns <= start_ns <= end_ns")
        invalid_native(dict(config, research_input=[]),
                       "independent snapshot Replay requires one checksum-pinned Polymarket book snapshot projection")
        print(json.dumps(dict(command=command, task=task["task_id"], window=selected["window"],
                              outcome=replay["outcome"], orders=replay["orders"], fills=replay["fills"],
                              report_sha256=digest, report_size_bytes=len(raw))))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--native-bin", required=True, type=Path)
    with tempfile.TemporaryDirectory(prefix="single-") as tmp:
        check(Path(tmp), parser.parse_args().native_bin.resolve())
