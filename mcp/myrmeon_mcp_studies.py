"""Checksum-pinned external cohorts. No renderer paths or executable inputs."""

from datetime import datetime, timezone
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import time

import myrmeon_event_study as events
import myrmeon_mcp_experiments as experiments
from myrmeon_mcp_experiments import obj, DIGEST, TEXT
from myrmeon_mcp_ledger import atomic_write_text, canonical_json, file_lock, sha256_text
from myrmeon_mcp_rustbridge import BridgeError
from myrmeon_mcp_schema import validate

INPUT = {"type": "string", "pattern": "^[a-zA-Z0-9][a-zA-Z0-9_-]{0,79}$"}
OFFSET = {"type": "integer", "minimum": 0}
SCHEMAS = {
    "read_event_study": obj({
        "run_id": DIGEST, "task_id": {"type": "string", "pattern": "^task-[0-9a-f]{24}$"},
        "report_sha256": DIGEST, "experiment_id": experiments.KEY,
        "event_id": TEXT, "series": TEXT, "scenario": OFFSET, "offset": OFFSET,
        "mapping": {"type": "object", "maxProperties": 8},
        "group": {"type": "string", "enum": ["all", "entered", "skipped", "won", "lost", "unknown"]},
        "step_ms": {"type": "integer", "minimum": 1, "maximum": 86400000},
    }, []),
    "freeze_prediction_study": obj(
        {"input_id": INPUT, "sha256": DIGEST, "rules": {"type": "object", "maxProperties": 32}},
        ["input_id", "sha256"],
    ),
    "run_prediction_study": obj({"run_id": DIGEST}),
    "read_prediction_study": obj(
        {
            "run_id": DIGEST,
            "scenario": OFFSET,
            "reason": TEXT,
            "offset": OFFSET,
            "limit": {"type": "integer", "minimum": 1, "maximum": 50},
        },
        [],
    ),
}
DESCRIPTIONS = {
    "read_event_study": "Read event-time traces and cohort distributions. Use run_id + scenario + event_id (market), task_id + report_sha256 + event_id (order), or experiment_id + offset (registered .events.json or optional mapping of a pinned CSV/JSON/JSONL attachment). Optional group, series and step_ms. No execution.",
    "read_prediction_study": "Omit run_id to list local research-reports/study-inputs JSON IDs and SHA256. With run_id page an external scenario by reason. Evidence JSON is the full export.",
    "freeze_prediction_study": "Pin input, implementation and rules before evaluating. Epoch seconds. Options: anchors [[300,420]], delays [2,30], extras [0], curves [archive], evidence NEXT_BOOK, split [trainStart,trainEnd,testStart,testEnd], excluded IDs. See Polymarket research guide.",
    "run_prediction_study": "Evaluate a frozen external cohort by ID, export evidence and register its report once. No native tasks or orders.",
}


def engine():
    path = Path(__file__).resolve().parents[1] / "tools/research/polymarket/holdout.py"
    spec = importlib.util.spec_from_file_location("myrmeon_external_holdout", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def child(root, name):
    path = root / name
    if path.is_symlink() or path.resolve().parent != root.resolve():
        raise ValueError("unsafe research reference")
    return path


def save(path, text):
    if path.exists():
        if path.read_bytes() != text.encode():
            raise BridgeError("STUDY_INTEGRITY_FAILED", "Conflicting immutable study output")
    else:
        atomic_write_text(path, text)


def read_input(folder, key):
    if not re.fullmatch(INPUT["pattern"], key):
        raise ValueError("invalid source id")
    path = child(folder, key + ".json")
    if not path.is_file() or path.stat().st_size > 32 * 1024**2:
        raise ValueError("missing input or larger than 32 MiB")
    raw = path.read_bytes()
    return raw, hashlib.sha256(raw).hexdigest()


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), default=str, allow_nan=False)


def execute(product, name, args, ledger):
    if name == "read_event_study":
        if sum(k in args for k in ("run_id", "task_id", "experiment_id")) != 1:
            raise ValueError("choose exactly one event source")
        allowed = {"group", "step_ms"}
        if "task_id" in args:
            allowed.update(("task_id", "report_sha256", "event_id", "series"))
        elif "experiment_id" in args:
            allowed.update(("experiment_id", "offset", "series", "mapping"))
        else:
            allowed.update(("run_id", "scenario", "event_id"))
        if args.keys() - allowed:
            raise ValueError("unexpected arguments for this event source")
        if "task_id" in args:
            if args.get("group") in ("won", "lost"):
                raise ValueError("order state does not establish a win or loss")
            if not args.get("report_sha256") or not args.get("event_id"):
                raise ValueError("provide report_sha256 and logical order ID")
            return events.native(product, args, ledger)
        if "experiment_id" in args:
            return events.external(product, args, experiments)
    root = child(product.data_root, "research-reports")
    inputs = child(root, "study-inputs")
    state = product.state / "prediction-studies"
    key = args.get("run_id")
    offset = args.get("offset", 0)
    limit = args.get("limit", 20)
    if name == "read_prediction_study" and not key:
        keys = sorted(
            p.stem
            for p in inputs.glob("*.json")
            if re.fullmatch(INPUT["pattern"], p.stem)
            and not p.is_symlink()
            and p.is_file()
            and p.stat().st_size <= 32 * 1024**2
        )
        page = keys[offset : offset + limit]
        return {
            "inputs": [dict(input_id=k, sha256=read_input(inputs, k)[1]) for k in page],
            "next_offset": offset + limit if len(keys) > offset + limit else None,
        }
    if name == "freeze_prediction_study":
        _, sha = read_input(inputs, args["input_id"])
        if sha != args["sha256"]:
            raise ValueError("source hash changed")
        lock = engine().study_lock(args.get("rules", {}), sha)
        if len(encode(lock)) > 48000:
            raise ValueError("rules exceed 48 KiB")
        key = sha256_text(canonical_json([product.principal, lock]))
        folder = state / key
        folder.mkdir(exist_ok=True, parents=True)
        with file_lock(folder / ".freeze.lock"):
            path = folder / "lock.json"
            if not path.exists():
                save(path, encode(dict(input_id=args["input_id"], lock=lock, frozen_at_ns=time.time_ns())))
        return dict(run_id=key, commitment=lock["commitment"], state="FROZEN")
    if not key or not re.fullmatch("[0-9a-f]{64}", key):
        raise ValueError("invalid run id")
    folder = state / key
    doc = json.loads((folder / "lock.json").read_bytes())
    lock = doc["lock"]
    if sha256_text(canonical_json([product.principal, lock])) != key:
        raise ValueError("lock mismatch")
    receipt = folder / "receipt.json"
    if name == "run_prediction_study":
        with file_lock(folder / ".run.lock"):
            if not receipt.exists():
                raw, sha = read_input(inputs, doc["input_id"])
                rows = json.loads(raw)
                if not isinstance(rows, list) or not 1 <= len(rows) <= 10000:
                    raise ValueError("expected 1 to 10000 market records")
                result = engine().evaluate_study(lock, rows, sha)
                refs = publish(product, root, key, doc, result, ledger)
                save(receipt, encode(refs))
    if not receipt.exists():
        if name == "read_event_study":
            raise ValueError("study has not run")
        return dict(run_id=key, state="FROZEN", rules=lock["rules"])
    refs = json.loads(receipt.read_bytes())
    exp = experiments.load(product, refs["experiment_id"])
    if refs["report"] != exp["report"] or refs["export"] != exp["evidence"][0]:
        raise ValueError("receipt mismatch")
    if exp["parameters"].get("run_id") != key:
        raise ValueError("wrong experiment")
    path = child(child(root, "studies"), key + ".json")
    raw = path.read_bytes()
    if hashlib.sha256(raw).hexdigest() != exp["evidence"][0]["sha256"]:
        raise ValueError("export digest changed")
    if experiments.verified(root, exp["report"], True) != "VERIFIED":
        raise ValueError("report integrity failed")
    data = json.loads(raw)
    idx = args.get("scenario", 0)
    scenario = data["scenarios"][idx]
    if name == "read_event_study":
        if data["lock"] != lock or scenario["scenario"] != idx:
            raise ValueError("scenario identity mismatch")
        try:
            source, sha = read_input(inputs, doc["input_id"])
            pinned = (source, "VERIFIED") if sha == lock["input_sha256"] else (None, "INPUT_CHANGED")
        except (OSError, ValueError):
            pinned = (None, "INPUT_UNAVAILABLE")
        rows = [r for r in data["rows"] if r["scenario"] == idx]
        return dict(run_id=key, experiment_id=refs["experiment_id"],
                    **events.prediction(data, lock, rows, pinned, engine(), args))
    rows = [
        r
        for r in data["rows"]
        if r["scenario"] == idx and ("reason" not in args or args["reason"] == r["reason"])
    ]
    return dict(
        **refs,
        run_id=key,
        state="REGISTERED",
        audit=data["audit"],
        evidence=data["evidence"],
        entry_rule={k: lock["rules"][k] for k in (
            "signal", "lead_min", "lead_max", "minimum", "pullback", "min_qty", "min_notional", "wait"
        ) if k in lock["rules"]},
        scenario_count=len(data["scenarios"]),
        scenario=scenario,
        matched=len(rows),
        rows=rows[offset : offset + limit],
        next_offset=offset + limit if len(rows) > offset + limit else None
    )


def publish(product, root, key, doc, result, ledger):
    output = child(root, "studies")
    output.mkdir(parents=True, exist_ok=True)

    def write(suffix, text):
        path = child(output, key + suffix)
        save(path, text)
        return dict(id="studies/" + path.name, sha256=sha256_text(text))

    evidence = write(".json", encode({**doc, **result}))
    method = result["evidence"]
    audit = result["audit"]
    lines = [
        "# External prediction study",
        "",
        method + " · " + key,
        "No native execution. Closing capital includes unresolved positions at cost.",
        "",
        "Full evidence: [" + key + ".json](" + key + ".json)",
        "",
        "|Case|Signal anchors (s)|Delay (s)|Signals|Raw samples|Eligible|Paired|Estimates|Status|Capital|",
        "|---|---|---|---|---|---|---|---|---|---|",
    ]
    for s in result["scenarios"]:
        lines.append(
            "|"
            + "|".join(
                str(x)
                for x in (
                    s["scenario"],
                    s["anchors"],
                    s["delay"],
                    s["signals"],
                    s["raw_samples"],
                    s["available"],
                    s["paired"]["n"],
                    s["estimated"],
                    s["status"],
                    s["total_at_cost"],
                )
            )
            + "|"
        )
        if s["sampling_warning"]:
            lines.append(
                "|Sampling bias warning|"
                + str(s["forecast_hits"])
                + "/"
                + str(s["forecast_tested"])
                + "|||||||||"
            )
    report = write(".md", "\n".join(lines) + "\n")

    def iso(t):
        return datetime.fromtimestamp(int(t), timezone.utc).isoformat()

    rules = doc["lock"]["rules"]
    payload = dict(
        hypothesis=rules["signal"],
        market="Polymarket",
        contract="Outcome cohort",
        direction="Per signal",
        status=(
            "MISSING_DATA"
            if any(s["status"] in ("MISSING_DATA", "UNKNOWN") for s in result["scenarios"])
            else "COMPLETE"
        ),
        parameter_version="external-cohort/1",
        parameters={"run_id": key, "rules": rules},
        window=dict(start_utc=iso(audit["first_slot"]), end_utc=iso(audit["last_slot"] + 1)),
        sources=[dict(id="study-inputs/" + doc["input_id"] + ".json", sha256=doc["lock"]["input_sha256"])],
        execution=method,
        fees=encode(rules["curves"])[:500],
        slippage=encode(rules["extras"])[:500],
        latency=encode(rules["delays"])[:500],
        initial_capital=str(rules["initial"]),
        metrics=json.loads(encode(audit)),
        report=report,
        evidence=[evidence],
        task_ids=[],
        sample_size=audit["markets"],
        result=method + " · " + str(len(result["scenarios"])) + " scenarios",
    )
    validate(experiments.SCHEMAS["register_research_experiment"], payload)
    preview = experiments.register(product, {**payload, "preview": True}, ledger)
    registered = experiments.register(product, payload, ledger)
    eid = registered["experiment"]["experiment_id"]
    if eid != preview["experiment"]["experiment_id"] or experiments.load(product, eid)["report"] != report:
        raise ValueError("registration mismatch")
    return dict(experiment_id=eid, report=report, export=evidence)


def call(product, name, args, ledger):
    try:
        return execute(product, name, args, ledger)
    except (
        ValueError,
        TypeError,
        IndexError,
        KeyError,
        ArithmeticError,
        OSError,
        AttributeError,
        RecursionError,
    ) as exc:
        detail = (
            str(exc)[:160] if type(exc) is ValueError else "Check input, rules, scenario and file integrity"
        )
        raise BridgeError("INVALID_PREDICTION_STUDY", detail) from exc
