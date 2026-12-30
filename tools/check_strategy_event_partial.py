"""Process-level proof: real external Python strategy reads real partial-fill events.

An isolated Polymarket loopback peer (``polymarket_native_peer.py``), the real
``myrmeon-supervisor`` (Journal + trading service), a real ``myrmeon-reader`` and
the real ``myrmeon-strategy-worker`` run together.  The Worker is a LIVE_CONTROLLED
strategy with a static execution authorization and a real operator callback root
staged from ``examples/custom-strategy/strategy_events_partial.py``.  Its
``CUSTOM_STRATEGY`` first rule sets ``events: true`` and the second rule is a
``PLACE_NATIVE`` GTC BUY 10.

The synthetic peer accepts that one order, matches six shares and keeps the
original four shares open (``PARTIALLY_FILLED``/LIVE).  The real Service verifies
the trade/receipt through the normal native adapter, applies the increment to the
Economic Core and exports the Core ``FILL_APPLIED`` event as ``STRATEGY_EVENT``.
The real Python ``on_event`` updates durable callback memory, and the next cut
delivers position=6 and the remaining cash reservation=2.38 before any terminal.

Only isolated loopback, a fresh temporary PostgreSQL cluster and synthetic
credentials are used.  No real account, installed profile, exchange or network is
touched.  The peer serves the same trade row twice (duplicate evidence) and the
assertions require one booking, position 6 and reservation 2.38 (not 12).

Pass ``--other-strategy`` to add a second real external Python strategy worker
and order (``other-strategy``) as a negative control.  Each strategy still has one
independent logical first leg and no second-leg post; each Python state contains
only its own order/fill and excludes the other strategy's ids.

Usage:
  python -B tools/check_strategy_event_partial.py \
      --bin-dir <candidate myrmeon-*.exe directory> \
      --pg-bin <isolated PostgreSQL bin directory> \
      --out <fresh scratch directory> \
      --isolated-python <direct CPython 3.12 executable>
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from hashlib import sha256
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
HERE = Path(__file__).resolve().parent
for _path in (str(HERE), str(ROOT / "mcp"), str(ROOT / "release/runtime")):
    if _path not in sys.path:
        sys.path.insert(0, _path)

import check_r1_acceptance as accept  # noqa: E402
from check_strategy_paper import cli, read, save, EXE  # noqa: E402
from check_supervised_execution import database  # noqa: E402
from check_supervised_retirement import wait_for  # noqa: E402
from research.prepare_paper_callback import prepare  # noqa: E402

STRATEGY = "strategy-events-partial"
STRATEGY_NAME = "strategy_events_partial"
OTHER_STRATEGY = "other-strategy"
SOURCE = ROOT / "examples/custom-strategy/strategy_events_partial.py"
MODE = "LIVE_CONTROLLED"
PRODUCT = "PREDICTION_CLAIM"
REQUIRED_KINDS = [
    "ORDER_INSTALLED",
    "TRANSPORT_INSTALLED",
    "TRANSPORT_INSTALLED",
    "ORDER_ACKNOWLEDGED",
    "FILL_APPLIED",
]
EXPECTED_EVENT_COUNTS = {
    "ORDER_INSTALLED": 1,
    "TRANSPORT_INSTALLED": 2,
    "ORDER_ACKNOWLEDGED": 1,
    "FILL_APPLIED": 1,
}
LIMITATIONS = [
    "The isolated peer generates the partial fill inside its controlled accept path; "
    "no real exchange, network or account is used.",
    "The order intentionally remains PARTIALLY_FILLED with four shares open through "
    "the service shutdown, so no ORDER_TERMINAL is produced. Partial delivery is "
    "therefore observed while the order is still open rather than only before a "
    "later terminal event.",
    "This proof covers the strategy-event observation path. It does not claim a "
    "second-leg send is safe: no second-leg placement intent, order or peer write "
    "occurs here and the strategy always returns zero after its first leg.",
    "PLACE_NATIVE projects no OPEN_ORDER_QUANTITY/projected_position for an open "
    "native order (the Core reports them as unknown). The next cut's outstanding "
    "state is observed as position=6 and CASH_RESERVED=2.38 from Core and Service.",
    "The exact in-Python entry timestamp is not captured. The Worker trace records "
    "the wall time after on_event returned (observed_wall_ns), the next cut's "
    "handled wall time and the logical/economic revision. These bracket callback "
    "completion and the next cut; no cross-process kernel timing is claimed.",
    "No external-account order is created in this proof. The default mode has "
    "only the strategy's own order/fill; --other-strategy adds a second real "
    "strategy worker/order to show that another strategy's Core events do not "
    "enter this strategy's memory. This does not exercise a non-strategy "
    "external-account fill.",
]


def sha256_file(path):
    h = sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def load_optional(path):
    try:
        return read(Path(path))
    except (OSError, ValueError):
        return None


def parse_trace(path):
    path = Path(path)
    if not path.exists():
        return []
    rows = []
    for line in path.read_bytes().splitlines(keepends=True):
        if line.endswith(b"\n"):
            rows.append(json.loads(line))
    return rows


def process_identity(pid, expected_exe, out):
    """Record the live Worker PID/image and match it to the --bin-dir image hash."""
    script = (
        "$p=Get-CimInstance Win32_Process -Filter 'ProcessId=%d' | "
        "Select-Object ProcessId,Name,CreationDate,ExecutablePath,CommandLine; "
        "$p | ConvertTo-Json -Compress"
    ) % int(pid)
    try:
        text = subprocess.check_output(
            ["powershell", "-NoProfile", "-Command", script],
            timeout=30, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        ).decode("utf-8", "replace").strip()
        row = json.loads(text) if text else None
    except Exception as error:  # evidence must not hide a failed observation
        return {"observed": False, "error": repr(error), "pid": int(pid)}
    if not isinstance(row, dict) or row.get("ProcessId") != int(pid):
        return {"observed": False, "error": "worker pid not found", "pid": int(pid)}
    path = row.get("ExecutablePath") or ""
    actual = sha256_file(path) if path and Path(path).is_file() else None
    expected = sha256_file(expected_exe) if Path(expected_exe).is_file() else None
    return {
        "observed": True,
        "pid": int(pid),
        "name": row.get("Name"),
        "created": row.get("Created"),
        "executable_path": path,
        "sha256": actual,
        "expected_sha256": expected,
        "build_match": actual is not None and actual == expected,
        "command_line_matches_lane": os.path.normcase(str(out)) in os.path.normcase(row.get("CommandLine") or ""),
    }


def make_rules(source_sha256):
    return [
        {"id": "decide", "when": {"kind": "ALWAYS"}, "action": {
            "kind": "CUSTOM_STRATEGY", "name": STRATEGY_NAME, "language": "PYTHON",
            "version": 1, "source_sha256": source_sha256, "events": True,
            "inputs": {
                "bid": {"kind": "BEST_BID"},
                "position": {"kind": "POSITION"},
                "reserved": {"kind": "ECONOMIC", "field": "CASH_RESERVED"},
            },
            "outputs": ["target"],
        }},
        {"id": "enter", "when": {"kind": "ALWAYS"}, "action": {
            "kind": "PLACE_NATIVE", "side": "BUY",
            "quantity": {"kind": "STRATEGY_OUTPUT", "name": "target"},
            "price": {"kind": "CONST", "value": "0.5"},
            "native_order": {"order_type": "GTC"},
        }},
    ]


def compose(bins, fixture, source_sha256, strategy=STRATEGY, rules=None):
    spec = cli["compose"](strategy, fixture.scope, fixture.binding,
                          rules if rules is not None else make_rules(source_sha256))
    spec.update(action="compose", python_worker=True)
    proc = subprocess.run(
        [str(bins / ("myrmeon-replay" + EXE)), "--research"],
        input=json.dumps(spec).encode(), capture_output=True, timeout=60,
    )
    assert proc.returncode == 0, proc.stderr.decode(errors="replace")
    composed = json.loads(proc.stdout)
    assert composed.get("ok") is True, composed.get("validation")
    request = composed["request"]
    manifest = request["manifest"]
    manifest_digest = next(
        item["sha256"] for item in composed["validation"]["digests"]["values"]
        if item["name"] == "manifest"
    )
    program_digest = sha256(
        json.dumps(request["program"], sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()
    return dict(request=request, manifest=manifest, manifest_digest=manifest_digest,
                program_digest=program_digest, composed=composed)


def write_case(out, bins, pg_bin, isolated_python, other_strategy=False):
    out = Path(out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    evidence = accept.Evidence(out / "evidence")
    scenario = dict(fill_gtc=True, partial_gtc=6, duplicate_fill_rows=True)
    with database(out, pg_bin) as db:
        fixture = accept.Fixture(out, bins, pg_bin, scenario, "strategy-events-partial").build()
        workers = {}
        worker_logs = []
        closed = False
        try:
            lane_out = fixture.out
            profile = lane_out / "profile"
            staged = prepare(profile, SOURCE, language="PYTHON")
            (profile / "python-profile.json").rename(profile / "operator-profile.json")
            if isolated_python is not None:
                save(profile / "operator-profile.json", {"python": str(isolated_python.resolve())})
            source_sha256 = staged["source_sha256"]
            assert source_sha256 == sha256_file(SOURCE)

            built = compose(bins, fixture, source_sha256)
            manifest = built["manifest"]
            assert manifest["mode_compat"] == ["LIVE_CONTROLLED", "LIVE"], manifest["mode_compat"]
            assert manifest["native_program_digest"] == built["program_digest"]
            assert manifest["order_deadline_ns"] == 2_000_000_000
            assert "VENUE_NATIVE_ORDER" in manifest["authorized_capabilities"]
            other_built = None
            if other_strategy:
                # The second Worker has no dependency on the first book's cash.
                other_rules = make_rules(source_sha256)
                other_rules[0]["action"]["inputs"].pop("reserved")
                other_built = compose(bins, fixture, source_sha256,
                                      strategy=OTHER_STRATEGY, rules=other_rules)
                assert other_built["manifest"]["native_program_digest"] == other_built["program_digest"]
                assert other_built["manifest"]["order_deadline_ns"] == 2_000_000_000

            svc = read(lane_out / "service.json")
            def grant_for(strategy, item):
                return dict(schema="myrmeon-strategy-execution-authorization/1",
                            authorization_ref="strategy-event-fixture-grant-" + strategy,
                            strategy_id=strategy, strategy_version="v1",
                            manifest_digest=item["manifest_digest"],
                            max_order_deadline_ns=5_000_000_000, auth_generation=1,
                            program_digest=item["program_digest"])

            grants = [grant_for(STRATEGY, built)]
            allocations = [dict(strategy=STRATEGY, asset="pUSD", amount="18")]
            if other_strategy:
                grants.append(grant_for(OTHER_STRATEGY, other_built))
                allocations = [dict(strategy=STRATEGY, asset="pUSD", amount="9"),
                               dict(strategy=OTHER_STRATEGY, asset="pUSD", amount="9")]
            svc["allocations"] = allocations
            svc["capital"]["cap"] = "18"
            grant = grants[0]
            svc["execution_authorizations"] = grants
            # This is a strategy lane, not an operator personal contract. Remove the
            # personal-only manual_operator marker; operator::restore rejects it when
            # no approved manual exit contract is configured.
            svc["execution_risk"].pop("manual_operator", None)
            svc["execution_risk"]["account_watch"] = True
            save(lane_out / "service.json", svc)

            def worker_config(strategy, item, directory, ready_name):
                directory.mkdir(parents=True, exist_ok=True)
                return dict(
                    fixture.scope, strategy_id=strategy, service_addr=svc["bind"],
                    boot_file=svc["boot_file"], token=svc["token"],
                    logical_run=svc["logical_run"], mode=MODE, manifest=item["manifest"],
                    program=item["request"]["program"], engine="component-plan",
                    decision_triggers=item["manifest"]["decision_triggers"],
                    source_bindings=item["manifest"]["source_bindings"],
                    component_plan=item["manifest"]["calculation_plan"],
                    state_path=str(directory / "worker-state.json"),
                    log_path=str(directory / "worker.jsonl"),
                    ready_file=str(directory / ready_name),
                    report_path=str(directory / "worker-report.json"),
                )

            other_dir = lane_out / "other-worker"
            save(lane_out / "worker.json",
                 worker_config(STRATEGY, built, lane_out, "worker-ready.json"))
            if other_strategy:
                save(other_dir / "worker.json",
                     worker_config(OTHER_STRATEGY, other_built, other_dir, "ready.json"))

            fixture.start()
            fixture.await_watch(seconds=30)
            workers = {}
            worker_logs = []
            worker_specs = [(STRATEGY, lane_out, "worker-ready.json")]
            if other_strategy:
                worker_specs.append((OTHER_STRATEGY, other_dir, "ready.json"))
            journal = accept.Journal(db, lane_out)
            for strategy, directory, ready_name in worker_specs:
                if strategy == OTHER_STRATEGY:
                    # Even an idle decision can invalidate the first Worker's
                    # economic revision. Establish the first accepted identity
                    # before admitting the second Worker. Both stay connected
                    # through the second partial fill and the forced disconnect.
                    wait_for(lambda: any(row["event_type"] == "ORDER_INSTALLED"
                                         for row in journal.events()), bool, seconds=25)
                log = (directory / "worker.log").open("wb")
                worker_logs.append(log)
                workers[strategy] = subprocess.Popen(
                    [str(bins / ("myrmeon-strategy-worker" + EXE)),
                     "--config", str(directory / "worker.json")],
                    env=dict(fixture.env, MYRMEON_TRACE_DIR=str(directory)),
                    cwd=str(lane_out), stdout=log, stderr=log,
                )
                ready = directory / ready_name
                wait_for(lambda ready=ready: read(ready) if ready.exists() else {},
                         bool, seconds=25)
                if strategy == STRATEGY:
                    fixture.start_reader()
            worker = workers[STRATEGY]
            trace_path = lane_out / "worker-trace.jsonl"

            def fill_rows():
                try:
                    return [row for row in journal.events() if row["event_type"] == "FILL_APPLIED"]
                except Exception:
                    return []

            expected_orders = 2 if other_strategy else 1
            wait_for(fill_rows, lambda rows: len(rows) >= expected_orders, seconds=45)

            def trace_now():
                return parse_trace(trace_path)

            def next_cut_after_fill():
                rows = trace_now()
                index = next((i for i, row in enumerate(rows)
                              if row.get("kind") == "STRATEGY_EVENT"
                              and row.get("event", {}).get("kind") == "FILL_APPLIED"), None)
                if index is None:
                    return None
                return next((row for row in rows[index + 1:] if row.get("kind") == "EVENT"), None)

            wait_for(trace_now, lambda rows: next_cut_after_fill() is not None, seconds=35)

            expected_reserved = "4.76" if other_strategy else "2.38"
            expected_position = "12" if other_strategy else "6"

            def partial_status():
                status = read(lane_out / "service-status.json")
                resp = status.get("responsibilities") or {}
                orders = resp.get("orders") or []
                positions = resp.get("positions") or []
                position_total = str(sum(int(row.get("quantity", "0")) for row in positions))
                if (status.get("fills") == expected_orders
                        and status.get("open_orders") == expected_orders
                        and len(orders) == expected_orders
                        and all(order.get("state") == "PARTIALLY_FILLED"
                                and order.get("installed_qty") == "6" for order in orders)
                        and resp.get("reserved") == [{"amount": expected_reserved, "asset": "pUSD"}]
                        and position_total == expected_position):
                    return status
                return None

            wait_for(partial_status, bool, seconds=30)
            before_close_rows = journal.events()
            before_close_trace = trace_now()
            worker_identity = process_identity(worker.pid, bins / ("myrmeon-strategy-worker" + EXE), lane_out)
            base_identity = accept.live_process_identity(fixture)

            worker_identities = {STRATEGY: worker_identity}
            if other_strategy:
                worker_identities[OTHER_STRATEGY] = process_identity(
                    workers[OTHER_STRATEGY].pid,
                    bins / ("myrmeon-strategy-worker" + EXE), lane_out)
            # Close the Service so the real Worker EOF path writes its final state
            # checkpoint and report. This is what makes the last cut's callback state
            # durable for inspection; it is not a Service-verified clean STOP.
            fixture.close()
            closed = True
            for log in worker_logs:
                log.close()
            worker_logs.clear()
            worker_exits = {}
            for strategy, proc in workers.items():
                try:
                    proc.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
                    raise AssertionError(f"strategy worker {strategy} did not exit after Service EOF")
                worker_exits[strategy] = proc.returncode
            worker_exit = worker_exits[STRATEGY]

            rows = journal.events()
            trace = parse_trace(trace_path)
            other_trace = parse_trace(other_dir / "worker-trace.jsonl") if other_strategy else []
            peer = accept.peer_events(lane_out)
            posts = accept.peer_posts(lane_out)
            cancels = accept.peer_cancels(lane_out)
            status = read(lane_out / "service-status.json")
            state = read(lane_out / "worker-state.json")
            snapshot = json.loads(bytes.fromhex(state["state_bytes"]))
            memory = snapshot.get("callback_memory") or {}
            memory_doc = json.loads(memory.get("state") or "{}")
            report = load_optional(lane_out / "worker-report.json") or {}
            other_state = read(other_dir / "worker-state.json") if other_strategy else None
            other_snapshot = (json.loads(bytes.fromhex(other_state["state_bytes"]))
                              if other_state else None)
            other_memory = (other_snapshot or {}).get("callback_memory") or {}
            other_memory_doc = (json.loads(other_memory.get("state") or "{}")
                                if other_memory else {})
            other_report = load_optional(other_dir / "worker-report.json") if other_strategy else {}

            checks = {}
            observed = {}
            jobs = {}

            # -- real processes and identity ------------------------------------
            checks["worker_process_match"] = bool(
                worker_identity.get("observed") and worker_identity.get("build_match"))
            checks["service_process_identity"] = bool(base_identity.get("ok"))
            # Forced Service loss must preserve a diagnostic checkpoint without
            # claiming the verified STOP required for a clean Worker exit.
            def lost_input(code, result, checkpoint):
                return (code == 1 and result.get("input_failure") in {"WORKER_INPUT_EOF", "WORKER_INPUT_RESET"}
                        and result.get("final_clean_completion") is False
                        and checkpoint.get("resume", {}).get("clean_close") is False)

            checks["worker_detected_service_loss"] = lost_input(worker_exit, report, state)
            checks["worker_no_engine_error"] = report.get("engine_errors") == 0
            if other_strategy:
                other_identity = worker_identities[OTHER_STRATEGY]
                checks["other_worker_process_match"] = bool(
                    other_identity.get("observed") and other_identity.get("build_match"))
                checks["other_worker_detected_service_loss"] = lost_input(
                    worker_exits.get(OTHER_STRATEGY), other_report, other_state)
                checks["other_worker_no_engine_error"] = (
                    other_report.get("engine_errors") == 0)
            jobs["worker_exit_code"] = worker_exit
            jobs["other_worker_exit_code"] = worker_exits.get(OTHER_STRATEGY)
            jobs["worker_process"] = worker_identity
            jobs["service_process_identity"] = base_identity

            # -- one first leg per strategy, real auth/risk/Gateway to loopback peer
            installed_all = [row for row in rows if row["event_type"] == "ORDER_INSTALLED"]
            fills = [row for row in rows if row["event_type"] == "FILL_APPLIED"]
            terminals = [row for row in rows if row["event_type"] == "ORDER_TERMINAL"]
            releases = [row for row in rows if row["event_type"] == "RESERVATION_RELEASED"]
            acks_all = [row for row in rows if row["event_type"] == "ORDER_ACKNOWLEDGED"]
            transports_all = [row for row in rows if row["event_type"] == "TRANSPORT_INSTALLED"]
            installed = [row for row in installed_all
                         if row["event"].get("strategy_instance") == STRATEGY]
            acks = [row for row in acks_all
                    if row["event"].get("strategy_instance") == STRATEGY]
            transports = [row for row in transports_all
                          if row["event"].get("strategy_instance") == STRATEGY]
            fills_primary = [row for row in fills
                             if row["event"].get("strategy_instance") == STRATEGY]
            other_fills = [row for row in fills
                           if row["event"].get("strategy_instance") == OTHER_STRATEGY]
            other_installed = [row for row in installed_all
                               if row["event"].get("strategy_instance") == OTHER_STRATEGY]
            other_acks = [row for row in acks_all
                          if row["event"].get("strategy_instance") == OTHER_STRATEGY]
            other_transports = [row for row in transports_all
                                if row["event"].get("strategy_instance") == OTHER_STRATEGY]
            orders = (status.get("responsibilities") or {}).get("orders") or []
            intents = [row for row in trace if row.get("kind") == "INTENT"]
            placement_intents = [
                action for row in intents for action in row.get("actions", [])
                if action.get("kind") in ("PLACE_NATIVE", "PLACE_NATIVE_BOUND", "PLACE_IOC",
                                          "BUY_IOC", "SELL_ALL_IOC", "BUY_FAK_BUDGET",
                                          "TARGET_POSITION_IOC")
            ]
            order_id = installed[0]["order_ref"] if len(installed) == 1 else None
            other_order_id = other_installed[0]["order_ref"] if len(other_installed) == 1 else None
            fill = fills_primary[0] if len(fills_primary) == 1 else {}
            other_fill = other_fills[0] if len(other_fills) == 1 else {}
            fill_event = fill.get("event") or {}
            fill_payload = fill.get("payload") or {}
            fill_ref = fill_event.get("fill_ref") or fill_payload.get("fill_ref")
            fill_report = fill_payload.get("report") or {}
            fill_settlement = fill_payload.get("settlement") or {}
            other_fill_event = other_fill.get("event") or {}
            other_fill_payload = other_fill.get("payload") or {}
            other_fill_ref = (other_fill_event.get("fill_ref")
                              or other_fill_payload.get("fill_ref"))
            ack = acks[0] if len(acks) == 1 else {}
            other_ack = other_acks[0] if len(other_acks) == 1 else {}
            resp = status.get("responsibilities") or {}
            orders_by_strategy = {order.get("strategy"): order for order in orders}
            primary_order = orders_by_strategy.get(STRATEGY) or {}
            other_order = orders_by_strategy.get(OTHER_STRATEGY) or {}
            position_total = str(sum(int(row.get("quantity", "0"))
                                     for row in (resp.get("positions") or [])))

            def ack_venue(row):
                payload = row.get("payload") or {}
                value = payload.get("venue_order_id")
                if value is None:
                    value = (payload.get("report") or {}).get("venue_order_id")
                return value

            primary_post_id = ack_venue(ack)
            other_post_id = ack_venue(other_ack)
            post = next((row for row in posts if row.get("id") == primary_post_id), {})
            other_post = next((row for row in posts if row.get("id") == other_post_id), {})

            checks["one_installed_order"] = (
                len(installed) == 1 and bool(primary_order)
                and primary_order.get("order_id") == order_id)
            checks["peer_posts_match_expected"] = (
                len(posts) == expected_orders and len(cancels) == 0)
            checks["first_leg_place_native_intent"] = (
                len(placement_intents) == 1
                and placement_intents[0]["kind"] == "PLACE_NATIVE"
                and placement_intents[0]["side"] == "BUY"
                and placement_intents[0]["qty"] == "10"
                and placement_intents[0]["price"] == "0.5"
                and placement_intents[0]["native_order"] == {"order_type": "GTC"})
            checks["peer_saw_exact_first_leg"] = bool(
                post and post.get("shares") == 6 and post.get("full_shares") == 10
                and post.get("principal") == 3_000_000 and post.get("fee") == 120_000
                and post.get("full_principal") == 5_000_000 and post.get("resting") is True
                and post.get("original_price") == "0.5")
            expected_grants = {(STRATEGY, built["manifest_digest"], built["program_digest"])}
            if other_strategy:
                expected_grants.add((OTHER_STRATEGY, other_built["manifest_digest"],
                                     other_built["program_digest"]))
            checks["authorized_worker_grant"] = (
                len(svc["execution_authorizations"]) == expected_orders
                and {(row.get("strategy_id"), row.get("manifest_digest"), row.get("program_digest"))
                     for row in svc["execution_authorizations"]} == expected_grants
                and len(svc["allocations"]) == expected_orders)
            checks["ack_matches_peer_order"] = bool(
                ack and primary_post_id and post.get("id") == primary_post_id)

            # -- verified incremental fill while the remainder is still open -----
            checks["one_fill_applied"] = (
                len(fills_primary) == 1 and len(fills) == expected_orders)
            checks["fill_is_partial_six"] = bool(
                fill
                and fill_payload.get("qty") == "6"
                and fill_payload.get("fee") == "0.12"
                and fill_payload.get("price") == "0.5"
                and fill_payload.get("kind") == "PARTIALLY_FILLED"
                and fill_report.get("qty") == "6"
                and fill_report.get("fee") == "0.12"
                and fill_report.get("kind") == "PARTIALLY_FILLED"
                and fill_report.get("price") == "0.5")
            checks["fill_identity_matches_order_and_peer"] = bool(
                fill_event.get("strategy_instance") == STRATEGY
                and fill_event.get("order_ref") == order_id
                and fill_payload.get("fill_ref") == fill_ref
                and fill_ref
                and fill_report.get("venue_order_id") == post.get("id")
                and fill_report.get("native_trade_id")
                and fill_report.get("native_trade_id") == fill_payload.get("native_trade_id"))
            checks["no_terminal_no_release"] = (
                len(terminals) == 0 and len(releases) == 0
                and ((status.get("responsibilities") or {}).get("pending_fills") == 0)
                and ((status.get("responsibilities") or {}).get("terminal_missing") == 0))
            checks["core_partial_outstanding"] = bool(
                status.get("fills") == expected_orders
                and status.get("gateway_sent") == expected_orders
                and status.get("open_orders") == expected_orders
                and resp.get("reserved") == [{"amount": expected_reserved, "asset": "pUSD"}]
                and position_total == expected_position
                and primary_order.get("state") == "PARTIALLY_FILLED"
                and primary_order.get("installed_qty") == "6"
                and primary_order.get("reserved_cash") == "2.38"
                and primary_order.get("strategy") == STRATEGY
                and all(order.get("state") == "PARTIALLY_FILLED"
                        and order.get("installed_qty") == "6" for order in orders))
            # Confirm the peer really served duplicate evidence for this one fill.
            trade_rows = []
            order_rows = []
            for row in peer:
                get = row.get("get")
                if isinstance(get, str) and "/data/trades" in get:
                    trade_rows.extend(((row.get("result") or {}).get("data") or []))
                if isinstance(get, str) and "/data/order/" in get:
                    order_rows.append(row.get("result") or {})
            unique_trade_ids = sorted({r.get("id") for r in trade_rows if r.get("id")})
            checks["duplicate_trade_rows_served"] = (
                len(trade_rows) >= 2 * expected_orders
                and len(unique_trade_ids) == expected_orders)
            checks["peer_order_readback_live_six"] = any(
                row.get("size_matched") == "6" and row.get("status") == "LIVE"
                and row.get("original_size") == "10" for row in order_rows)
            jobs["duplicate_trade_rows"] = {"rows": len(trade_rows),
                                            "unique_trade_ids": unique_trade_ids}
            # Duplicate evidence must not double-book or accumulate to 12.
            checks["duplicate_not_double_booked"] = bool(
                status.get("fills") == expected_orders
                and len(fills) == expected_orders
                and position_total == expected_position
                and all(order.get("installed_qty") == "6" for order in orders))

            # -- callback event order and the next cut's state ---------------------
            strategy_events = [row for row in trace if row.get("kind") == "STRATEGY_EVENT"]
            event_kinds = [row["event"]["kind"] for row in strategy_events]
            fill_strategy_events = [row for row in strategy_events
                                    if row["event"].get("kind") == "FILL_APPLIED"]
            checks["worker_trace_event_sequence"] = (
                event_kinds == REQUIRED_KINDS
                and len(fill_strategy_events) == 1
                and fill_strategy_events[0]["event"].get("order_id") == order_id
                and fill_strategy_events[0]["event"].get("fill_ref") == fill_ref
                and fill_strategy_events[0]["event"].get("report", {}).get("qty") == "6")
            checks["strategy_event_ids_same_as_journal"] = bool(
                order_id and fill_ref
                and all(row["event"].get("order_id") in (None, order_id) for row in strategy_events)
                and all(row["event"].get("fill_ref") in (None, fill_ref) for row in strategy_events))
            fill_index = next((i for i, row in enumerate(trace)
                               if row.get("kind") == "STRATEGY_EVENT"
                               and row.get("event", {}).get("kind") == "FILL_APPLIED"), None)
            next_cut_index = next((i for i, row in enumerate(trace)
                                   if fill_index is not None and i > fill_index
                                   and row.get("kind") == "EVENT"), None)
            next_cut = trace[next_cut_index] if next_cut_index is not None else None
            checks["fill_callback_before_next_cut"] = (
                fill_index is not None and next_cut_index is not None and fill_index < next_cut_index)
            checks["next_cut_covers_fill_revision"] = bool(
                next_cut and fill_event.get("financial_revision") is not None
                and next_cut.get("economic_revision", -1) >= fill_event["financial_revision"]
                and next_cut.get("engine_error") is None)
            post_fill_intents = [
                row for index, row in enumerate(trace)
                if fill_index is not None and index > fill_index and row.get("kind") == "INTENT"
            ]
            checks["no_second_leg_placement_intent"] = (
                len(placement_intents) == 1
                and len(post_fill_intents) >= 1
                and all(row.get("actions") and all(a.get("kind") == "NO_ORDER"
                                                   for a in row["actions"])
                        for row in post_fill_intents))
            checks["no_post_fill_peer_write"] = (
                len(posts) == expected_orders and len(cancels) == 0)
            checks["no_post_fill_order"] = (
                len(installed_all) == expected_orders
                and len(acks_all) == expected_orders
                and len(transports_all) == 2 * expected_orders)

            # Durable callback memory: the same order/fill ids, updated state, and
            # the next valid cut seeing position 6 with reservation 2.38.
            fills_memory = memory_doc.get("fills") or []
            checks["callback_memory_has_one_fill"] = (
                len(fills_memory) == 1
                and fills_memory[0].get("order_id") == order_id
                and fills_memory[0].get("fill_ref") == fill_ref
                and fills_memory[0].get("qty") == "6"
                and fills_memory[0].get("fee") == "0.12"
                and fills_memory[0].get("kind") == "FILL_APPLIED"
                and fills_memory[0].get("sequence") == fill_event.get("sequence")
                and fills_memory[0].get("epoch") == fill_event.get("stream_epoch"))
            checks["callback_memory_event_counts"] = (
                memory_doc.get("event_counts") == EXPECTED_EVENT_COUNTS)
            checks["callback_memory_updated_next_cut"] = bool(
                memory_doc.get("entered") is True
                and memory_doc.get("decision_count", 0) >= 2
                and (memory_doc.get("first_decision") or {}).get("position") == "0"
                and (memory_doc.get("last_decision") or {}).get("position") == "6"
                and (memory_doc.get("last_decision") or {}).get("reserved") == "2.38"
                and (memory_doc.get("last_decision") or {}).get("bid") == "0.25")
            checks["worker_state_cursor_and_program"] = (
                memory.get("schema") == "external/1"
                and memory.get("program") == built["program_digest"]
                and memory.get("epoch") == fill_event.get("stream_epoch")
                and memory.get("sequence") == fill_event.get("sequence")
                and isinstance(memory.get("last_event"), str)
                and len(memory.get("last_event", "")) == 64)
            checks["worker_final_account_position"] = (
                state.get("account", {}).get("position") == "6"
                and state.get("account", {}).get("base_free") == "6"
                and state.get("account", {}).get("projected_position") is None)
            checks["memory_has_only_own_order"] = (
                {entry.get("order_id") for entry in fills_memory} == {order_id}
                and all(row["event"].get("order_id") in (None, order_id) for row in strategy_events)
                and ((status.get("responsibilities") or {}).get("order_count") == expected_orders))
            if fill_strategy_events and fill_strategy_events[0].get("observed_wall_ns"):
                callback_wall_ns = fill_strategy_events[0]["observed_wall_ns"]
            else:
                callback_wall_ns = None
            next_cut_wall_ns = (next_cut or {}).get("cut_handled_wall_ns")
            post_row = next((row for row in peer
                             if "post" in row and row["post"].get("id") == post.get("id")), {})
            checks["callback_completion_before_next_cut_wall"] = (
                callback_wall_ns is not None and next_cut_wall_ns is not None
                and callback_wall_ns <= next_cut_wall_ns)
            jobs["callback_timing"] = {
                "peer_post_started_wall_ns": post_row.get("started_wall_ns"),
                "peer_post_received_wall_ns": post_row.get("received_wall_ns"),
                "callback_observed_wall_ns": callback_wall_ns,
                "next_cut_handled_wall_ns": next_cut_wall_ns,
                "note": ("Worker-wall timestamps bracket on_event completion and the next "
                         "cut; exact Python entry time is not measured."),
            }

            if other_strategy:
                other_strategy_events = [row for row in other_trace
                                         if row.get("kind") == "STRATEGY_EVENT"]
                other_fills_memory = other_memory_doc.get("fills") or []
                other_intents = [row for row in other_trace if row.get("kind") == "INTENT"]
                other_placements = [
                    action for row in other_intents for action in row.get("actions", [])
                    if action.get("kind") in ("PLACE_NATIVE", "PLACE_NATIVE_BOUND", "PLACE_IOC",
                                              "BUY_IOC", "SELL_ALL_IOC", "BUY_FAK_BUDGET",
                                              "TARGET_POSITION_IOC")
                ]
                other_fill_index = next(
                    (i for i, row in enumerate(other_trace)
                     if row.get("kind") == "STRATEGY_EVENT"
                     and row.get("event", {}).get("kind") == "FILL_APPLIED"), None)
                other_post_fill_intents = [
                    row for index, row in enumerate(other_trace)
                    if other_fill_index is not None and index > other_fill_index
                    and row.get("kind") == "INTENT"
                ]
                checks["other_strategy_own_first_leg"] = bool(
                    len(other_installed) == 1 and other_order_id
                    and len(other_placements) == 1
                    and other_placements[0].get("kind") == "PLACE_NATIVE"
                    and other_placements[0].get("side") == "BUY"
                    and other_placements[0].get("qty") == "10"
                    and other_placements[0].get("price") == "0.5"
                    and other_post and other_post.get("id") == other_post_id
                    and other_post.get("shares") == 6
                    and other_post.get("full_shares") == 10)
                checks["other_strategy_one_fill"] = bool(
                    len(other_fills) == 1 and other_fill_ref
                    and other_fill_payload.get("qty") == "6"
                    and other_order.get("state") == "PARTIALLY_FILLED"
                    and other_order.get("installed_qty") == "6")
                checks["other_strategy_no_second_leg"] = (
                    len(other_placements) == 1
                    and len(other_post_fill_intents) >= 1
                    and all(row.get("actions") and all(a.get("kind") == "NO_ORDER"
                                                       for a in row["actions"])
                            for row in other_post_fill_intents)
                    and len(posts) == 2 and len(cancels) == 0
                    and all(order.get("strategy") in (STRATEGY, OTHER_STRATEGY)
                            for order in orders))
                checks["other_strategy_trace_only_own_events"] = (
                    all(row["event"].get("order_id") in (None, other_order_id)
                        for row in other_strategy_events)
                    and all(row["event"].get("fill_ref") in (None, other_fill_ref)
                            for row in other_strategy_events))
                checks["other_memory_has_only_own_fill"] = (
                    len(other_fills_memory) == 1
                    and other_fills_memory[0].get("order_id") == other_order_id
                    and other_fills_memory[0].get("fill_ref") == other_fill_ref
                    and other_memory_doc.get("event_counts") == EXPECTED_EVENT_COUNTS
                    and (other_memory_doc.get("last_decision") or {}).get("position") == "6")
                checks["primary_memory_excludes_other_strategy"] = (
                    all(entry.get("order_id") != other_order_id for entry in fills_memory)
                    and all(row["event"].get("order_id") != other_order_id
                            for row in strategy_events)
                    and other_order_id not in (order_id or "")
                    and other_fill_ref not in json.dumps(memory_doc))
                checks["primary_trace_excludes_other_order"] = (
                    all(row["event"].get("order_id") != other_order_id
                        for row in strategy_events))

            observed.update({
                "journal_rows": rows,
                "journal_fill": fill,
                "worker_trace": trace,
                "worker_state_account": state.get("account"),
                "worker_state_callback_memory": memory,
                "worker_state_callback_doc": memory_doc,
                "worker_report": report,
                "service_status": status,
                "peer_posts": posts,
                "peer_cancels": cancels,
                "peer_trade_rows": trade_rows,
                "peer_order_readbacks": order_rows,
                "worker_exit": worker_exit,
                "worker_exits": worker_exits,
                "before_close_row_count": len(before_close_rows),
                "before_close_trace_count": len(before_close_trace),
                "composed_manifest": manifest,
                "grant": grant,
            })
            if other_strategy:
                observed.update({
                    "other_strategy_events": other_trace,
                    "other_worker_state_account": other_state.get("account"),
                    "other_worker_state_callback_memory": other_memory,
                    "other_worker_state_callback_doc": other_memory_doc,
                    "other_worker_report": other_report,
                    "other_order_id": other_order_id,
                    "other_fill_ref": other_fill_ref,
                    "other_peer_post": other_post,
                })

            failed = [name for name, ok in checks.items() if not ok]
            proof_id = ("STRATEGY_EVENT_PARTIAL_OTHER_STRATEGY" if other_strategy
                        else "STRATEGY_EVENT_PARTIAL")
            extra = {
                "worker-trace.jsonl": trace,
                "worker-state.json": state,
                "worker-state-snapshot.json": snapshot,
                "worker-report.json": report,
                "worker-process-identity.json": worker_identity,
                "service-process-identity.json": base_identity,
                "strategy-program.json": built["request"],
                "strategy-grant.json": grant,
                "result.json": {"checks": checks, "observed": observed},
            }
            if other_strategy:
                extra.update({
                    "other-worker-trace.jsonl": other_trace,
                    "other-worker-state.json": other_state,
                    "other-worker-state-snapshot.json": other_snapshot,
                    "other-worker-report.json": other_report,
                    "other-worker-process-identity.json": worker_identities[OTHER_STRATEGY],
                    "other-strategy-program.json": other_built["request"],
                    "other-strategy-grant.json": grant_for(OTHER_STRATEGY, other_built),
                })
            raw_artifacts = evidence.snapshot(
                proof_id, fixture, journal_events=rows, extra=extra)
            limitations = list(LIMITATIONS)
            if other_strategy:
                limitations.append(
                    "--other-strategy is enabled: a second real external Python strategy "
                    "worker/order (other-strategy) was added as a negative control. Each "
                    "strategy has exactly one logical first leg; total peer posts are two "
                    "(one per strategy) and there is no second-leg post. The other order "
                    "is an independent strategy order, not an external-account order.")
            payload = {
                "schema": "myrmeon-strategy-event-proof/1",
                "id": proof_id,
                "environment": "isolated loopback, synthetic peer, disposable PostgreSQL",
                "candidate_root": str(ROOT),
                "bin_dir": str(Path(bins).resolve()),
                "bins": {p.name: sha256_file(p) for p in sorted(Path(bins).glob("myrmeon-*.exe"))},
                "process_identity": {
                    "base": base_identity,
                    "strategy_worker": worker_identity,
                    **({"other_strategy_worker": worker_identities[OTHER_STRATEGY]}
                       if other_strategy else {}),
                },
                "source": {"path": str(SOURCE.relative_to(ROOT)).replace("\\", "/"),
                           "sha256": source_sha256},
                "strategy": {"id": STRATEGY, "name": STRATEGY_NAME, "version": 1,
                             "mode": MODE, "events": True,
                             "program_digest": built["program_digest"],
                             "manifest_digest": built["manifest_digest"]},
                **({"other_strategy": {
                    "id": OTHER_STRATEGY, "name": STRATEGY_NAME, "version": 1,
                    "mode": MODE, "events": True,
                    "program_digest": other_built["program_digest"],
                    "manifest_digest": other_built["manifest_digest"],
                    "economic_inputs": False,
                }} if other_strategy else {}),
                "checks": checks,
                "observed": observed,
                "limitations": limitations,
                "raw_artifacts": raw_artifacts,
                "recorded_utc_ns": time.time_ns(),
            }
            proof_path = evidence.dir / "proof" / (proof_id + ".json")
            proof_path.parent.mkdir(parents=True, exist_ok=True)
            proof_path.write_text(json.dumps(payload, indent=1, sort_keys=True), encoding="utf-8")
            # Never leave a false green: missing/failed checks raise below.
            for name, ok in checks.items():
                print(("PASS " if ok else "FAIL ") + name, flush=True)
            summary = {
                "proof": str(proof_path),
                "proof_sha256": sha256_file(proof_path),
                "checks_passed": sum(1 for ok in checks.values() if ok),
                "checks_total": len(checks),
                "failed_checks": failed,
                "order_id": order_id,
                "fill_ref": fill_ref,
                "position": position_total,
                "reserved": (status.get("responsibilities") or {}).get("reserved"),
                "fills": status.get("fills"),
                "posts": len(posts),
                "cancels": len(cancels),
                "peer_post_id": post.get("id"),
                "worker_pid": worker.pid,
                "worker_exit": worker_exit,
                "worker_trace_events": event_kinds,
                "callback_memory_state": memory_doc,
                "callback_timing": jobs["callback_timing"],
                "duplicate_trade_rows": jobs["duplicate_trade_rows"],
                "other_strategy": other_order_id if other_strategy else None,
                "other_fill_ref": other_fill_ref if other_strategy else None,
                "other_peer_post_id": other_post.get("id") if other_strategy else None,
                "limitations": limitations,
            }
            print("STRATEGY_EVENT_PARTIAL_RESULT " + json.dumps(summary, sort_keys=True), flush=True)
            assert not failed, "failed checks: " + ", ".join(failed)
            return {"ok": True, "summary": summary, "proof": str(proof_path)}
        except Exception:
            print("STRATEGY_EVENT_PARTIAL_FAILED", flush=True)
            for name in ("service.log", "worker.log", "supervisor.log", "reader.log",
                         "service-status.install-errors.log"):
                path = out / "test" / name
                if path.exists():
                    print("==", name, "==", flush=True)
                    print(path.read_text(encoding="utf-8", errors="replace")[-2500:], flush=True)
            raise
        finally:
            for proc in list(workers.values()):
                if proc is not None and proc.poll() is None:
                    proc.kill()
                    try:
                        proc.wait(timeout=5)
                    except Exception:
                        pass
            for log in worker_logs:
                try:
                    log.close()
                except Exception:
                    pass
            if not closed:
                try:
                    fixture.close()
                except Exception:
                    pass


def main(argv=None):
    if not __debug__:
        raise SystemExit("Acceptance requires Python assertions. Disable -O/PYTHONOPTIMIZE.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", required=True, type=Path,
                        help="candidate directory with myrmeon-*.exe binaries")
    parser.add_argument("--pg-bin", required=True, type=Path,
                        help="isolated PostgreSQL bin directory (not a DSN)")
    parser.add_argument("--out", required=True, type=Path,
                        help="fresh scratch output directory")
    parser.add_argument("--isolated-python", type=Path,
                        default=Path(os.environ.get("MYRMEON_TEST_ISOLATED_PYTHON")
                                     or sys._base_executable),
                        help="direct CPython 3.12+ executable readable by the low-integrity "
                             "operator launcher (not a venv launcher)")
    parser.add_argument("--other-strategy", action="store_true",
                        help="add a second real strategy worker/order (other-strategy) as a "
                             "negative control: each strategy has one independent first leg "
                             "and neither strategy's memory receives the other's events")
    args = parser.parse_args(argv)
    args.out = args.out.resolve()
    if args.out.exists():
        if any(args.out.iterdir()):
            parser.error(f"--out must be a fresh empty directory: {args.out}")
    else:
        args.out.mkdir(parents=True)
    if not args.isolated_python.is_file():
        parser.error(f"direct isolated Python not found: {args.isolated_python}")
    bins = args.bin_dir.resolve()
    result = write_case(args.out, bins, args.pg_bin.resolve(), args.isolated_python,
                        other_strategy=args.other_strategy)
    print("PASS strategy event partial process proof:", result["proof"], flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
