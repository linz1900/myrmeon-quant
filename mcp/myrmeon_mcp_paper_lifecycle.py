"""Paper lifecycle through the existing desktop implementation, with durable MCP intents."""
from __future__ import annotations

import ipaddress
import json
import os
from pathlib import Path
import re
import subprocess
import sys

from myrmeon_mcp_ledger import atomic_write_text, canonical_json, file_lock, sha256_text
from myrmeon_mcp_policy import GrantStore, PolicyError

START = "start_paper_service"
SHUTDOWN = "shutdown_paper_service"
PAUSE = "pause_paper_strategy"
RESUME = "resume_paper_strategy"
ID = r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$"
DIGEST = r"^[a-f0-9]{64}$"


def _tool(name, description):
    fields = {"request_id": ID, "confirmed_digest": DIGEST}
    required = ["request_id"]
    if name in (PAUSE, RESUME):
        fields.update(strategy_id=ID)
        required.append("strategy_id")
    if name == RESUME:
        fields.update(approval_ref=ID, gateway_approval_ref=ID)
    return dict(name=name, description=description + " Configured Paper lane only. First omit confirmed_digest "
                "for review. Verify the target, then repeat with the same request_id and returned digest as "
                "confirmed_digest. Reuse that ID after a disconnect. A receipt is not proof of readiness.",
                inputSchema=dict(type="object", required=required, additionalProperties=False,
                                 properties={k: dict(type="string", pattern=v) for k, v in fields.items()}))


TOOLS = [
    _tool(START, "Launch the existing prepared Paper Supervisor."),
    _tool(SHUTDOWN, "Request shutdown of the reviewed Paper Supervisor. Requires durable STOP for the current "
          "lane launch and completed settlement. Shutdown does not issue STOP. After a confirmed refusal, "
          "resolve the cause and review again with a new request_id."),
    _tool(PAUSE, "Request pause of the reviewed active Paper installation."),
    _tool(RESUME, "Resume a reviewed paused Paper installation. Confirmation requires the existing operator "
          "approval_ref and any gateway_approval_ref returned by review. This tool grants neither."),
]
SCHEMAS = {row["name"]: row["inputSchema"] for row in TOOLS}


class _Refusal(ValueError):
    """Only fixed codes from this module can cross the helper boundary."""


def _validate(name, args):
    schema = SCHEMAS.get(name)
    if (not schema or not isinstance(args, dict) or not set(schema["required"]) <= args.keys()
            or not args.keys() <= schema["properties"].keys()
            or any(not isinstance(v, str) or not re.fullmatch(schema["properties"][k]["pattern"], v)
                   for k, v in args.items())):
        raise _Refusal("PAPER_REQUEST_INVALID")


def _hash(value):
    return sha256_text(canonical_json(value))


def _read(path):
    if path.is_symlink() or not path.is_file() or path.resolve().parent != path.parent:
        raise _Refusal("PAPER_CONFIG_INVALID")
    obj = json.loads(path.read_text(encoding="utf-8-sig"))
    if not isinstance(obj, dict):
        raise _Refusal("PAPER_CONFIG_INVALID")
    return obj


def _loopback(addr):
    host, _, port = str(addr).rpartition(":")
    try:
        return ipaddress.ip_address(host.strip("[]")).is_loopback and 0 < int(port) <= 65535
    except ValueError:
        return False


def _scope(lane, principal, name, binary):
    """Bind to the exact prepared simulator and never accept a caller-provided path."""
    control = _read(lane / "control.json")
    if control.get("mode") != "PAPER" or control.get("principal") != principal:
        raise _Refusal("PAPER_ONLY")
    service = _read(lane / "service.json")
    venue = service.get("venue")
    if (service.get("mode") != "PAPER" or not isinstance(venue, dict)
            or set(venue) - {"addr", "token"} or not _loopback(venue.get("addr"))
            or not _loopback(service.get("bind")) or control.get("control_addr") != service["bind"]
            or not control.get("timeline") or control.get("timeline") != service.get("timeline")
            or not control.get("control_token") or control["control_token"] != service.get("control_token")
            or service.get("strategy_management", {}).get("principal") != principal):
        raise _Refusal("PAPER_ONLY")
    sim = _read(lane / "venue.json")
    if (sim.get("bind") != venue["addr"] or sim.get("timeline") != control["timeline"]
            or not venue.get("token") or venue["token"] != sim.get("token")):
        raise _Refusal("PAPER_ONLY")
    snapshot = [str(lane), principal, control, service, sim]
    if name == START:
        cfg = _read(lane / "supervisor.json")
        programs = dict(journal="journal", venue="sim-venue", service="trading-service",
                        reader="reader", worker="strategy-worker")
        parts = cfg.get("components", {})
        if (cfg.get("schema") != "myrmeon-supervised-lane/1" or cfg.get("product_lane") is not True
                or cfg.get("scenario") != [] or any(cfg.get(k) != v for k, v in control.items())
                or Path(cfg["work_dir"]) != lane or Path(cfg["report_path"]) != lane / "supervisor-report.json"
                or not {"journal", "venue", "service", "reader"} <= set(parts) <= programs.keys()):
            raise _Refusal("PAPER_SUPERVISOR_INVALID")
        for key, part in parts.items():
            if (Path(part["config"]) != lane / (key + ".json")
                    or Path(part["program"]) != binary.with_name("myrmeon-" + programs[key] + binary.suffix)
                    or Path(part["log"]) != lane / (key + ".log")):
                raise _Refusal("PAPER_SUPERVISOR_INVALID")
            snapshot.append(_read(lane / (key + ".json")))
        snapshot.append(cfg)
    return _hash(snapshot), control["scope"]


def _launch(lane, scope):
    path = lane / "supervisor-report.json"
    if not path.exists():
        return None, "PREPARED"
    report = _read(path)
    if (report.get("schema") != "myrmeon-lane-status/1" or report.get("mode") != "PAPER"
            or report.get("scope") != scope or not isinstance(report.get("launch_id"), str)
            or not report["launch_id"]):
        raise _Refusal("PAPER_SUPERVISOR_REPORT_INVALID")
    return report["launch_id"], report["state"]


# Persist only an explicit, matched native rejection. Never copy native free text into MCP state.
_PUBLIC_REJECTIONS = {
    "DURABLE_LANE_STOP_AND_SETTLEMENT_REQUIRED", "CURRENT_DURABLE_STOP_REQUIRED", "PAPER_SHUTDOWN_REFUSED",
    "PAUSE_TARGET_MISMATCH", "PAUSE_LANE_UNAVAILABLE", "PAUSE_BOUNDARY_UNAVAILABLE_CHECK_STOP",
    "PAUSE_WORKER_UNSUPPORTED", "PAUSE_ARTIFACT_UNSUPPORTED", "PAUSE_RECEIPT_UNAVAILABLE",
    "RESUME_RECONCILED_EXCLUSIVE_LANE_REQUIRED", "RESUME_RECOVERY_REQUIRED", "RESUME_APPROVAL_REQUIRED",
    "RESUME_PAUSED_OWNER_REQUIRED", "RESUME_GATEWAY_APPROVAL_ALREADY_USED",
    "RESUME_SEPARATE_GATEWAY_APPROVAL_REQUIRED", "PAPER_ACTION_REFUSED",
}


def _rejection(code):
    return code if isinstance(code, str) and code in _PUBLIC_REJECTIONS else "PAPER_ACTION_REFUSED"


def _checked(reply):
    if reply.get("available") is not True:
        code = reply.get("error")
        if code in {"PAPER_INSTANCE_CHANGED", "PAPER_REVIEW_CHANGED", "PAPER_REVIEW_MISMATCH",
                    "PAPER_OUTCOME_UNCONFIRMED", "PAPER_APPROVAL_REQUIRED", "RESUME_APPROVAL_REQUIRED",
                    "RESUME_SEPARATE_GATEWAY_APPROVAL_REQUIRED", "PAPER_SUPERVISOR_UNAVAILABLE",
                    "RESUME_RECONCILED_EXCLUSIVE_LANE_REQUIRED", "RESUME_RECOVERY_REQUIRED",
                    "PAPER_SHUTDOWN_FAILED", "PAPER_SUPERVISOR_NOT_RUNNING"}:
            raise _Refusal(code)
        raise _Refusal("PAPER_ACTION_REFUSED")
    return reply


def _run(bridge, name, args, control, principal, binary, state, authorize):
    _validate(name, args)
    authorize()
    if control.name != "control.json" or control.is_symlink():
        raise _Refusal("PAPER_CONFIG_INVALID")
    lane = control.resolve(strict=True).parent
    scope_digest, scope = _scope(lane, principal, name, binary)
    if bridge._paper_lane({"lane_id": lane.name})[0] != lane:
        raise _Refusal("PAPER_ONLY")
    identity = _hash([principal, str(lane), name, args["request_id"], args.get("strategy_id")])
    command = "mcp-" + identity
    folder = state / "paper-lifecycle"
    folder.mkdir(parents=True, exist_ok=True)
    path = folder / (_hash([principal, args["request_id"]]) + ".json")
    with file_lock(path.with_suffix(".lock")):
        saved = _read(path) if path.exists() else None
        confirm = args.get("confirmed_digest")
        if saved is not None:
            if saved.get("identity") != identity or saved.get("scope") != scope_digest:
                raise _Refusal("PAPER_REQUEST_CONFLICT")
            if confirm and confirm != saved["review"]["digest"]:
                raise _Refusal("PAPER_REVIEW_CHANGED")
            if saved.get("attempt"):
                if confirm and saved["attempt"] != _hash(args):
                    raise _Refusal("PAPER_REQUEST_CONFLICT")
                if "receipt" not in saved:
                    raise _Refusal("PAPER_OUTCOME_UNCONFIRMED")
                if saved["receipt"].get("state") == "REJECTED":
                    raise _Refusal(_rejection(saved["receipt"]["error"]))
                return dict(saved["receipt"], replayed=True)
            if not confirm:
                return saved["review"]
        elif confirm:
            raise _Refusal("PAPER_REVIEW_REQUIRED")

        params = dict(lane_id=lane.name, command_id=command)
        public = dict(lane_id=lane.name, request_id=args["request_id"], command_id=command)
        review = dict(public, state="REVIEWED")
        if name in (START, SHUTDOWN):
            launch, phase = _launch(lane, scope)
            if name == START and phase not in ("PREPARED", "EXITED", "FAILED"):
                raise _Refusal("PAPER_SUPERVISOR_ALREADY_ACTIVE")
            if name == SHUTDOWN and (not launch or phase not in ("STARTING", "READY", "BLOCKED")):
                raise _Refusal("PAPER_SUPERVISOR_NOT_RUNNING")
            review.update(service_state=phase, digest=_hash([identity, scope_digest, launch, phase]))
        else:
            strategy = args["strategy_id"]
            entry = bridge._installation_registry(lane)["entries"].get(strategy)
            row = bridge._paper_current_row(control, entry)
            run = bridge._paper_run(row) if isinstance(row, dict) and row.get("strategy_id") == strategy else None
            if not run:
                raise _Refusal("PAPER_INSTANCE_CHANGED")
            public.update(strategy_id=strategy, run_digest=_hash(run))
            params.update(strategy_id=strategy, run_digest=public["run_digest"],
                          operation="pause-strategy" if name == PAUSE else "resume-paused-strategy")
            if name == RESUME:
                params.update(approval_ref=args.get("approval_ref"),
                              gateway_approval_ref=args.get("gateway_approval_ref"))
            if not confirm:
                result = _checked(bridge.paper_transition(params))
                review.update(public, approved=result["approved"], digest=result["digest"],
                              generation=result["generation"], service_epoch=result["service_epoch"])
                if result.get("gateway_approval_ref"):
                    review["gateway_approval_ref"] = result["gateway_approval_ref"]
            else:
                if public["run_digest"] != saved["review"]["run_digest"]:
                    raise _Refusal("PAPER_INSTANCE_CHANGED")
                if name == RESUME and not params["approval_ref"]:
                    raise _Refusal("RESUME_APPROVAL_REQUIRED")
                params["confirmed_digest"] = confirm

        if not confirm:
            atomic_write_text(path, canonical_json(dict(identity=identity, scope=scope_digest, review=review)))
            return review

        def claim():
            # The desktop has now repeated native review. Never re-dispatch an uncertain command.
            if _scope(lane, principal, name, binary)[0] != scope_digest:
                raise _Refusal("PAPER_INSTANCE_CHANGED")
            if name in (START, SHUTDOWN) and (confirm != review["digest"] or _launch(lane, scope) != (launch, phase)):
                raise _Refusal("PAPER_INSTANCE_CHANGED")
            authorize()
            saved["attempt"] = _hash(args)
            atomic_write_text(path, canonical_json(saved))

        if name == START:
            result = bridge.paper_start(params, before_dispatch=claim)
        elif name == SHUTDOWN:
            result = bridge.paper_shutdown(params, before_dispatch=claim,
                                           expected_launch=launch, command_id=command)
        else:
            result = bridge.paper_transition(params, before_dispatch=claim)
        if "attempt" in saved and result.get("available") is not True:
            if (result.get("available") is not False or result.get("state") != "REJECTED"
                    or result.get("command_id") != command):
                raise _Refusal("PAPER_OUTCOME_UNCONFIRMED")
            code = _rejection(result.get("error"))
            saved["receipt"] = dict(public, state="REJECTED", error=code)
            atomic_write_text(path, canonical_json(saved))
            raise _Refusal(code)
        _checked(result)
        status = "START_REQUESTED" if name == START else result["state"]
        if "attempt" not in saved:
            raise _Refusal("PAPER_INSTANCE_CHANGED")
        saved["receipt"] = dict(public, state=status, replayed=False)
        atomic_write_text(path, canonical_json(saved))
        return saved["receipt"]

def _worker():
    # Desktop imports configure their own paths, logging and stdio. Keep those in this helper.
    root = Path(__file__).resolve().parents[1]
    sys.path.insert(0, str(root / "desktop" / "bridge"))
    import workbench_bridge as bridge

    env = os.environ
    name, args = json.load(sys.stdin)
    principal = env["MYRMEON_MCP_PRINCIPAL"]
    grants = GrantStore(Path(env["MYRMEON_MCP_GRANT_FILE"]), principal)
    state = Path(env["MYRMEON_MCP_STATE_DIR"]) / "principals" / sha256_text(principal)
    with bridge.selected_dispatch(root, bridge.HERE):
        return _run(bridge, name, args, Path(env["MYRMEON_MCP_CONTROL_CONFIG"]), principal,
                    Path(env["MYRMEON_MCP_SUPERVISOR_BIN"]), state,
                    lambda: grants.require_capabilities(("paper",)))


def call(server, name, args):
    _validate(name, args)
    server.FACADE._authorize(name)
    env = dict(os.environ, MYRMEON_DESKTOP_ROOT=str(server.ROOT),
               MYRMEON_MCP_CONTROL_CONFIG=str(server.CONTROL_CONFIG.absolute()),
               MYRMEON_MCP_CONTROL_BIN=str(server.CONTROL_BIN.absolute()),
               MYRMEON_DESKTOP_CONTROL=str(server.CONTROL_BIN.absolute()),
               MYRMEON_MCP_SUPERVISOR_BIN=str(server.SUPERVISOR_BIN.absolute()),
               MYRMEON_MCP_GRANT_FILE=str(server.GRANT_FILE.absolute()),
               MYRMEON_MCP_PRINCIPAL=server.PRINCIPAL, MYRMEON_DATA_ROOT=str(server.DATA_ROOT),
               MYRMEON_MCP_STATE_DIR=str(server.STATE_DIR.absolute()),
               MYRMEON_DESKTOP_LOG_DIR=str(server.STATE_DIR.absolute() / "logs"))
    try:
        process = subprocess.run([sys.executable, "-X", "utf8", "-B", str(Path(__file__).resolve())],
                                 input=json.dumps([name, args]), text=True, encoding="utf-8",
                                 cwd=server.ROOT, env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                 timeout=150, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        reply = json.loads(process.stdout)
        if process.returncode or not isinstance(reply, dict):
            raise _Refusal("PAPER_OUTCOME_UNCONFIRMED")
        if "error" in reply:
            raise _Refusal(reply["error"])
        return reply
    except _Refusal:
        raise
    except (OSError, subprocess.SubprocessError, ValueError):
        raise ValueError("PAPER_OUTCOME_UNCONFIRMED") from None


if __name__ == "__main__":
    try:
        output = _worker()
    except _Refusal as exc:
        output = {"error": str(exc)}
    except PolicyError:
        output = {"error": "PERMISSION_DENIED"}
    except Exception:
        output = {"error": "PAPER_OUTCOME_UNCONFIRMED"}
    print(json.dumps(output))

