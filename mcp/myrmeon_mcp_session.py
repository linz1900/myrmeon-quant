"""Bounded, read-only entry. Research references never confer operating authority."""
import json
from functools import lru_cache
import re
import time
import uuid
from pathlib import Path

import myrmeon_rsi as rsi
from myrmeon_mcp_ledger import (
    LedgerIntegrityError, atomic_write_text, canonical_json, file_lock, sha256_text,
)
from myrmeon_mcp_policy import PolicyError
from myrmeon_mcp_schema import validate
from myrmeon_mcp_rustbridge import BridgeError

REVISION = "2.3.1"
DIGEST = {"type": "string", "pattern": "^[0-9a-f]{64}$"}
ID = {"type": "string", "pattern": "^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,79}$"}
CONTEXT = {
    "type": "object", "additionalProperties": False,
    "properties": {"known_context": {"oneOf": [DIGEST, {"type": "null"}]},
                   "text_only": {"type": "boolean"}},
}
RUN_ID = {"type": "string", "pattern": "^[0-9a-f]{32}$"}
UPDATE = {
    "type": "object", "additionalProperties": False,
    "required": ["action", "objective_id", "expected_revision"],
    "properties": {
        "action": {"enum": ["activate", "pause", "complete", "cancel"]},
        "objective_id": ID,
        "expected_revision": {"type": "integer", "minimum": 0},
        "title": {"type": "string", "minLength": 1, "maxLength": 160},
        "new_run": {"type": "boolean"},
        "resume_run_id": RUN_ID,
        "task_ids": {"type": "array", "maxItems": 8, "items": ID},
    },
}


def objective_file(instance, workspace):
    return instance.principal_state / ("objective-" + workspace + ".json")


def objective(path):
    if path.is_symlink() or path.resolve().parent != path.parent.resolve():
        raise ValueError("invalid objective location")
    try:
        with path.open("rb") as stream:
            raw = stream.read(8193)
    except FileNotFoundError:
        return {"revision": 0, "active": None}
    if len(raw) > 8192:
        raise ValueError("oversize objective")
    item = json.loads(raw)
    if (not isinstance(item, dict) or set(item) != {"revision", "active"}
            or type(item["revision"]) is not int or item["revision"] < 1):
        raise ValueError("invalid objective")
    row = item["active"]
    if row is not None:
        if not isinstance(row, dict) or type(row.get("updated_at_ns")) is not int:
            raise ValueError("invalid objective entry")
        validate(UPDATE, {"action": "activate", "expected_revision": 0,
                          "title": row["title"], "objective_id": row["objective_id"],
                          "task_ids": row["task_ids"]})
        if "local_run_id" in row:
            validate(RUN_ID, row["local_run_id"])
        if set(row) - {"local_run_id"} != {"objective_id", "title", "task_ids", "updated_at_ns"}:
            raise ValueError("invalid objective fields")
    return item


def workspace_id(data_root, config):
    return sha256_text(canonical_json([str(data_root.resolve()), str(config.resolve())]))


def research_workspace(data_root, objective_id, run_id=None):
    """Allocate once on activation. Reopening a run is read-only."""
    if (not re.fullmatch(ID["pattern"], objective_id) or objective_id.endswith(".")
            or Path(objective_id).is_reserved()):
        raise ValueError("Invalid objective directory")
    create = run_id is None
    if create:
        run_id = uuid.uuid4().hex
    if not re.fullmatch(RUN_ID["pattern"], run_id):
        raise ValueError("Invalid local run")

    root = data_root.resolve(strict=True)

    def directory(*parts):
        current = root
        for i, part in enumerate(parts):
            current /= part
            if current.is_symlink() or current.is_junction():
                raise ValueError("Unexpected workspace link")
            if create:
                current.mkdir(exist_ok=i != len(parts)-1)
            if not current.is_dir() or current.resolve(strict=True) != current:
                raise ValueError("Unexpected workspace location")
        return current

    work = directory("research-memory", "work", objective_id, "runs", run_id)
    output = directory("research-reports", "runs", objective_id, run_id)
    record = work / "run.json"
    info = dict(objective_id=objective_id, local_run_id=run_id,
                work=work.relative_to(root).as_posix(), output=output.relative_to(root).as_posix(),
                report_id=(output / "report.md").relative_to(root / "research-reports").as_posix())
    if create:
        atomic_write_text(record, canonical_json(info))
    else:
        if record.is_symlink() or not record.is_file() or record.stat().st_size > 8192:
            raise ValueError("Invalid run manifest")
        saved = json.loads(record.read_bytes())
        if not isinstance(saved, dict) or any(saved.get(k) != v for k, v in info.items()):
            raise ValueError("Run manifest mismatch")
    return dict(**info, task_root=str(work.parent.parent), work_dir=str(work), output_dir=str(output))


def update(instance, data_root, config, args):
    instance._authorize("update_research_objective")
    path = objective_file(instance, workspace_id(data_root, config))
    with file_lock(path.with_suffix(".lock")):
        current = objective(path)
        old = current["active"]
        if (current["revision"] != args["expected_revision"]
                or (old and old["objective_id"] != args["objective_id"])):
            raise ValueError("Refresh the objective before changing it")
        active = None
        workspace = None
        if ("new_run" in args or "resume_run_id" in args) and args["action"] != "activate":
            raise ValueError("Run selection requires activation")
        if args["action"] == "activate":
            if not args.get("title", "").strip():
                raise ValueError("Supply an explicit objective title")
            run = args.get("resume_run_id")
            if args.get("new_run") and run:
                raise ValueError("Choose either a new run or an existing one")
            if not args.get("new_run") and run is None and old:
                run = old.get("local_run_id")
            workspace = research_workspace(data_root, args["objective_id"], run)
            active = dict(local_run_id=workspace["local_run_id"], objective_id=args["objective_id"], title=args["title"],
                          task_ids=args.get("task_ids", []), updated_at_ns=time.time_ns())
        elif not old:
            raise ValueError("No matching active objective")
        result = dict(revision=current["revision"] + 1, active=active)
        atomic_write_text(path, canonical_json(result))
        return dict(result, research_workspace=workspace)


@lru_cache(maxsize=12)
def _stable_document(data_root, method, revision, source, stamp):
    return rsi.read_document(data_root, method, revision, source)


def document(root, data_root, entry, method=None, revision=None, source="workspace"):
    path = root / entry
    if path.resolve(strict=True) != path:
        raise ValueError("unexpected method location")
    stat = path.stat()
    stamp = (path, stat.st_ino, stat.st_size, stat.st_mtime_ns, stat.st_ctime_ns)
    return _stable_document(data_root, method, revision, source, stamp)


def core_documents(data_root, identity, known):
    skills = data_root / "skills"
    index = document(skills, data_root, "INDEX.md")["markdown"]
    methods = {}
    for method in rsi.METHODS:
        matches = re.findall(r"(?m)^\s*[-*]\s+\[" + re.escape(method) + r"\]\("
                             + re.escape(method) + r"/revisions/([^/]+)/SKILL\.md\)\s*$", index)
        if len(matches) == 1 and rsi.REVISION.fullmatch(matches[0]):
            methods[method] = matches[0]
    parent = "myrmeon-parent"
    if parent not in methods:
        raise ValueError("Parent selection is missing or ambiguous")
    docs = {
        "agents": document(rsi.PROGRAM_ROOT, data_root, "AGENTS.md", source="program"),
        "charter": document(rsi.PROGRAM_ROOT, data_root, "RSI-CHARTER.md", "charter", source="program"),
        "parent": document(skills, data_root, f"{parent}/revisions/{methods[parent]}/SKILL.md", parent, methods[parent]),
    }
    refs = {name: {"entry": doc["entry"], "sha256": sha256_text(doc["markdown"])}
            for name, doc in docs.items()}
    if any(not doc["markdown"].strip() for doc in docs.values()):
        raise ValueError("empty core method")
    fingerprint = sha256_text(canonical_json([identity, sha256_text(index), refs]))
    return dict(known_context=fingerprint, effective_methods=methods, core_documents=refs,
                documents={} if known == fingerprint else {k: v["markdown"] for k, v in docs.items()})


def allowed(instance, *scopes):
    try:
        instance._authorize("get_session_context", scopes)
        return True
    except PolicyError as exc:
        if exc.code != "PERMISSION_DENIED":
            raise
        return False


def risk_summary(instance, control_path, alerts):
    if not allowed(instance, "paper"):
        return {"state": "UNAUTHORIZED"}
    if not control_path.is_file():
        return {"state": "NOT_CONFIGURED"}
    try:
        reply, _ = instance._trusted_status(timeout_s=2)
    except (OSError, BridgeError, TimeoutError):
        reply = None
    if not isinstance(reply, dict) or type(reply.get("stopped")) is not bool:
        alerts.add("CONTROL_STATUS_UNAVAILABLE")
        return {"state": "UNAVAILABLE"}
    if reply["stopped"] or reply.get("gateway_stopped") or reply.get("send_control") == "PARENT_STOP":
        alerts.add("STOP")
    if reply.get("economic_restore_complete") is False:
        alerts.add("RECOVERY_INCOMPLETE")
    if reply.get("journal_backpressure"):
        alerts.add("JOURNAL_BACKPRESSURE")
    if reply.get("send_control") == "UNKNOWN":
        alerts.add("UNKNOWN")
    summary = {"state": "ONLINE"}
    for field in ("open_orders", "unknown_orders", "unresolved_unknown_orders", "unresolved_liabilities"):
        value = reply.get(field)
        summary[field] = value if type(value) is int and value >= 0 else None
        if summary[field]:
            alerts.add(field.upper())
    return summary


def session(instance, args, data_root, config, control_path, principal):
    grant = instance._authorize("get_session_context")
    workspace = workspace_id(data_root, config)
    root = rsi.PROGRAM_ROOT
    alerts = set()
    identity = dict(version="2.3.1", build_revision=REVISION, program_root=str(root),
                    workspace_id=workspace, principal=principal)
    info = dict(**identity, scopes=grant["granted_scopes"], parent_ready=False)
    if root.parent.name == "versions":
        try:
            pointer = json.loads((root.parent.parent / "current.json").read_bytes())
            if (root.parent.parent / pointer["dir"]).resolve() != root.resolve():
                alerts.add("RECONNECT_AFTER_UPGRADE")
        except (OSError, ValueError, KeyError, TypeError):
            alerts.add("INSTALL_IDENTITY_UNVERIFIED")
    if allowed(instance, "research"):
        info.update(data_root=str(data_root), research_memory_root=str(data_root / "research-memory"),
                    research_workspace_root=str(data_root / "research-memory" / "work"))
        try:
            info.update(core_documents(data_root, identity, args.get("known_context")))
            info["parent_ready"] = not alerts
        except (OSError, ValueError):
            alerts.add("CORE_DOCUMENT_UNAVAILABLE")
        try:
            state = objective(objective_file(instance, workspace))
            active = state["active"]
            info.update(active_objective=active, objective_revision=state["revision"])
            if active and active.get("local_run_id"):
                try:
                    info["research_workspace"] = research_workspace(
                        data_root, active["objective_id"], active["local_run_id"])
                except (ValueError, OSError):
                    alerts.add("RESEARCH_WORKSPACE_UNAVAILABLE")
        except (OSError, ValueError, KeyError, TypeError):
            alerts.add("OBJECTIVE_UNAVAILABLE")
    else:
        info["research"] = "UNAUTHORIZED"
    types = set()
    info["backtest_service"] = "UNAUTHORIZED"
    if allowed(instance, "research"):
        types.add("BACKTEST")
        try:
            info["backtest_service"] = "ONLINE" if instance.ledger.backtest_service_online() else "OFFLINE"
        except OSError:
            info["backtest_service"] = "UNKNOWN"
            alerts.add("BACKTEST_STATUS_UNAVAILABLE")
    if allowed(instance, "paper"):
        types.add("STRATEGY_PLAN")
    info["control"] = risk_summary(instance, control_path, alerts)
    try:
        info["active_tasks_count"] = instance.ledger.session_activity(
            types, info["control"]["state"] != "UNAUTHORIZED", alerts)
    except (LedgerIntegrityError, OSError, ValueError, TypeError, KeyError):
        alerts.add("LEDGER_UNVERIFIED")
        info["active_tasks_count"] = None
    info["critical_alerts"] = sorted(alerts)
    return info
