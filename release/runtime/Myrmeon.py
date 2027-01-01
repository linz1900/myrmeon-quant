"""First-run and operator commands for the Windows Myrmeon distribution."""
from __future__ import annotations

import argparse
from contextlib import ExitStack, contextmanager
from datetime import datetime, timezone
from hashlib import file_digest, sha256
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
from urllib.parse import urlsplit
from uuid import uuid4

sys.dont_write_bytecode = True
PROGRAM = Path(__file__).resolve().parents[1]
PROFILES = ("paper-spot", "controlled-binance-spot", "live-binance-spot",
            "live-binance-usdm", "live-polymarket")
NATIVE_MODE = ("LIVE", "LIVE_CONTROLLED")
NATIVE_BINS = {
    "journal": "myrmeon-journal", "venue": "myrmeon-sim-venue",
    "service": "myrmeon-trading-service", "reader": "myrmeon-reader",
    "worker": "myrmeon-strategy-worker",
}


def document(path):
    value = json.loads(path.read_text(encoding="utf-8-sig"))
    if not isinstance(value, dict):
        raise ValueError(f"Expected a JSON object in {path}")
    return value


def write(path, value):
    text = json.dumps(value, ensure_ascii=False, indent=2) + "\n"
    with path.open("x", encoding="utf-8", newline="\n") as stream:
        stream.write(text)


def binary(name):
    return PROGRAM / "bin" / (name + (".exe" if os.name == "nt" else ""))


def native(name, *arguments, request=None, timeout=45):
    encoded = None if request is None else json.dumps(request).encode()
    output = subprocess.run([binary(name), *arguments], input=encoded,
                            capture_output=True, timeout=timeout, check=False,
                            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    if output.returncode:
        raise ValueError(output.stderr.decode(errors="replace").strip()
                         or f"{name} exited with code {output.returncode}")
    return json.loads(output.stdout)


class RecoveryFault(ValueError):
    """A stable, renderer-safe recovery diagnosis carried over the existing bridge fault channel."""

    def __init__(self, code, message, *, phase, component=None, retryable=False,
                 submitted=False, launch_id=None, reported_at_ns=None, detail=None):
        super().__init__(message)
        self.code = code
        self.detail = message
        self.context = {
            "phase": phase,
            "component": component,
            "retryable": bool(retryable),
            "submitted": bool(submitted),
            "launch_id": launch_id,
            "reported_at_ns": reported_at_ns,
        }
        if isinstance(detail, dict):
            # Only caller-approved, non-secret fields belong here.
            self.context.update(detail)


def _pg_target(value):
    if not isinstance(value, dict):
        return None
    return {key: value.get(key) for key in ("host", "port", "user", "database")}


def _recovery_database(lane, *, deadline=None, local_only=False):
    """Check only the effective Journal target. Never return credentials or start a server."""
    config_root = None
    for ancestor in lane.parents:
        if ancestor.name == "personal":
            config_root = ancestor.parent
            break
        if (ancestor / "pg.json").is_file() and (ancestor / "operator-profile.json").exists():
            config_root = ancestor
            break
    if config_root is None and len(lane.parents) > 3:
        config_root = lane.parents[3]
    try:
        journal = document(lane / "journal.json")
        service = document(lane / "service.json")
        journal_pg = journal.get("pg")
        recovery_pg = (service.get("recovery") or {}).get("pg")
    except (OSError, ValueError, TypeError) as error:
        raise RecoveryFault(
            "RECOVERY_CONFIG_UNREADABLE",
            "无法读取原账户的数据库配置；本次恢复未启动服务。 / Cannot read the saved database configuration. No service was started for this recovery.",
            phase="configuration", component="journal", retryable=False,
        ) from error
    target = _pg_target(journal_pg)
    if target is None or journal_pg != recovery_pg:
        raise RecoveryFault(
            "RECOVERY_DB_CONFIG_MISMATCH",
            "原账户的 Journal 与服务保存了不同的数据库目标；本次恢复未启动服务。 / The original Journal and Service disagree on the database target. Nothing was started.",
            phase="configuration", component="journal", retryable=False,
        )
    current = None
    if config_root is not None and (config_root / "pg.json").is_file():
        try:
            configured = document(config_root / "pg.json")
            current = configured.get("pg", configured)
        except (OSError, ValueError):
            current = None
        if current is not None and _pg_target(current) != target:
            raise RecoveryFault(
                "RECOVERY_DB_CONFIG_MISMATCH",
                "当前数据库配置与原账户绑定的数据库不同；本次恢复未启动服务，未更改原账户。 / Current database settings differ from the original account binding. Nothing was started or changed.",
                phase="configuration", component="journal", retryable=False,
            )
    if not target.get("host") or type(target.get("port")) is not int:
        raise RecoveryFault(
            "RECOVERY_DB_CONFIG_INVALID",
            "原账户保存的数据库目标无效；本次恢复未启动服务。 / The saved database target is invalid. No service was started.",
            phase="configuration", component="journal", retryable=False,
        )
    if local_only and target["host"] not in ("127.0.0.1", "::1", "localhost"):
        return None
    try:
        with socket.create_connection((str(target["host"]), int(target["port"])), timeout=_recovery_budget(deadline,.75)):
            pass
    except OSError as error:
        endpoint = f"{target['host']}:{target['port']}"
        raise RecoveryFault(
            "RECOVERY_DB_UNREACHABLE",
            f"交易数据库未连接（{endpoint}）。本次恢复没有提交新订单，也没有重发原订单。请启动已配置的数据库后重试；Myrmeon 不会自动运行本机数据库脚本。 / Trading database unavailable. This recovery submitted no new order and replayed none. Start the configured database, then retry.",
            phase="database", component="journal", retryable=True,
            detail={"database": target.get("database"), "automatic_start": False},
        ) from error
    return {"target": target, "config_root": str(config_root) if config_root else None}


def use_external(path):
    path = path.resolve()
    if path.is_relative_to(PROGRAM):
        raise ValueError("Use a directory outside the program installation")
    return path


def loopback(host):
    if not host:
        return False
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return host == "localhost"


def local_addr(value):
    address = urlsplit("//" + value)
    if not loopback(address.hostname) or not address.port or address.username or address.path:
        raise ValueError("Expected a loopback address with an explicit port")
    return value


def ports(count):
    with ExitStack() as stack:
        listeners = [stack.enter_context(socket.socket()) for _ in range(count)]
        for listener in listeners:
            listener.bind(("127.0.0.1", 0))
        return [f"127.0.0.1:{listener.getsockname()[1]}" for listener in listeners]


def binding(market, alias, channel, schema, fields, scope):
    return {"schema": "myrmeon-source-binding/1", "alias": alias, **market, "channel": channel,
            "schema_version": schema, "required_fields": fields, "required_depth": 1,
            "freshness_ns": 0, "authorized_scope": scope}


def compare(left, op, value):
    return {"kind": "COMPARE", "left": left, "op": op, "right": {"kind": "CONST", "value": value}}


def rule(tag, when, amount):
    return {"id": tag, "when": when, "action": {"kind": "TARGET_POSITION_IOC",
            "quantity": {"kind": "CONST", "value": amount}, "price_offset_bps": 0}}


def compose(strategy, market, source, rules):
    return {"strategy_id": strategy, "strategy_version": "v1", "execution_scope": market,
            "component_plan": {"plan_id": "raw-only", "instances": [], "edges": [], "max_nodes": 8, "max_depth": 4},
            "source_bindings": [source], "decision_triggers": [source["channel"]],
            "order_deadline_ns": 2_000_000_000, "program": {"schema": "myrmeon-strategy-ir/1", "rules": rules}}


def research_example(args):
    examples = use_external(args.config_root) / "research-example"
    examples.mkdir()
    market = {"venue": "sim", "product": "SPOT", "instrument": "BTCUSDT"}
    scope = "data:controlled:read"
    source = binding(market, "book", "BOOK_SNAPSHOT", "synthetic-spot/1", ["best_bid", "best_ask"], scope)
    data = examples / "synthetic-book.jsonl"
    with data.open("x", encoding="utf-8", newline="\n") as stream:
        for index, bid in enumerate((99, 111, 109)):
            row = {"ts_ns": 1_700_000_000_000_000_000 + index * 1_000_000_000, "last_price": str(bid),
                   "bids": [{"price": str(bid), "qty": "10"}], "asks": [{"price": str(bid + 1), "qty": "10"}]}
            stream.write(json.dumps(row) + "\n")
    with data.open("rb") as stream:
        digest = file_digest(stream, "sha256").hexdigest()
    target = {"id": "example-spot", "execution_scope": market, "base": "BTC", "quote": "USDT", "fee_bps": 0,
              "domain": {**market, "domain_id": "example-spot", "risk_domain": "example-spot", "account": "simulation"},
              "balances": {"USDT": "500", "BTC": "0"}, "allocation": {"asset": "USDT", "amount": "500"},
              "risk": {"capital": "500", "limits": {"min_order_notional": "1", "max_order_notional": "200",
                       "max_in_flight_notional": "400", "max_open_orders": 4, "price_band_bps": 500}},
              "max_events": 100}
    dataset = {"id": "example-book", "label": "Synthetic book in quote per BTC", "path": data.name,
               "sha256": digest, "binding": source, "feed": {"format": "SYNTHETIC_SPOT_BOOK_JSONL",
               "provenance": "CONTROLLED_SYNTHETIC", "rules_version": "synthetic-spot/1"}}
    catalog = examples / "catalog.json"
    write(catalog, {"schema": "myrmeon-research-catalog/1", "datasets": [dataset], "targets": [target]})
    raw_bid = {"kind": "RAW_FIELD", "alias": "book", "field": "best_bid"}
    open_book = {"kind": "OR", "items": [compare(raw_bid, "EQ", "99"), compare(raw_bid, "EQ", "98")]}
    stop_buy = {"kind": "AND", "items": [open_book, compare({"kind": "RAW_FIELD", "alias": "book",
               "field": "best_ask"}, "LE", "100")]}
    request = compose("example-research", market, source, [rule("buy", stop_buy, "1"),
                      rule("close", compare(raw_bid, "EQ", "111"), "0")])
    submit = {"target_id": target["id"], "datasets": [{"dataset_id": dataset["id"], "alias": "book", "sha256": digest}],
              "initial_capital": "500"}
    write(examples / "compose.json", request)
    write(examples / "submit.json", submit)
    return {"catalog": str(catalog), "compose": request, "submit": submit}


def venue_example(args):
    target = PROGRAM / "config" / (args.profile + ".lane.json")
    symbol = getattr(args, "public_spot_symbol", None)
    if symbol is not None:
        match = re.fullmatch(r"([A-Z0-9]{1,20})USDT", symbol.upper())
        if args.profile != "paper-spot" or not match:
            raise ValueError("--public-spot-symbol requires the paper-spot profile and a Binance Spot USDT symbol")
        base = match.group(1)
        instrument = match.group()
        spec = document(target)
        service = spec["service"]
        reader = spec["reader"]
        reader.pop("fixture")
        reader.update(instrument=instrument, wire_public_ws="OFFICIAL", wire_rest_base="https://api.binance.com",
                      authorized_scope="data:public:binance-spot")
        service["domain"]["instrument"] = instrument
        service["market_sources"][0].update(instrument=instrument, authorized_scope=reader["authorized_scope"])
        service.update(base=base, balances={base: "0", "USDT": "0"}, allocations=[])
        service["capital"]["cap"] = "0"
        service["limits"].update(max_order_notional="0", max_in_flight_notional="0", max_open_orders=0)
        spec["managed_strategies"] = []
        destination = use_external(args.output)
        destination.parent.mkdir(parents=True, exist_ok=True)
        write(destination, spec)
        return {"profile": args.profile, "spec": str(destination), "instrument": instrument, "purpose": "PUBLIC_RESEARCH"}
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with target.open("rb") as source, args.output.open("xb") as output:
        shutil.copyfileobj(source, output)
    return {"profile": args.profile, "spec": str(args.output.resolve())}


def verified_python_source(root, request):
    first = request["program"]["rules"][0]["action"]
    if first.get("kind") != "CUSTOM_STRATEGY" or first.get("language") not in ("PYTHON", "RUST_PROCESS"):
        return
    rust = first["language"] == "RUST_PROCESS"
    digest = first.get("source_sha256")
    if not isinstance(digest,str) or not re.fullmatch(r"[0-9a-f]{64}",digest):
        raise ValueError("Expected a reviewed strategy digest")
    source = root / "strategies" / (digest + (".exe" if rust else ".py"))
    if not source.is_file() or source.resolve() != source or source.stat().st_size > (64 if rust else 4)*1024*1024:
        raise ValueError("Import the trusted strategy file under the private strategies directory by SHA-256")
    if sha256(source.read_bytes()).hexdigest() != digest:
        raise ValueError("Strategy digest mismatch")


def validated_live_request(request, mode="LIVE", *, operator=False):
    request = request.get("request", request)
    if not operator and any(rule["action"].get("kind") == "CUSTOM_STRATEGY" and rule["action"].get("language") != "RUST"
           for rule in request["program"]["rules"]):
        raise ValueError("External callback is replay-only in this CLI workflow. Use a staged Paper profile or a private operator contract.")
    manifest = request["manifest"]
    if mode == "LIVE" and manifest["strategy_id"] == "desk-tickets":
        raise ValueError("Manual is reserved for confirmed orders")
    if mode not in NATIVE_MODE or mode not in manifest["mode_compat"]:
        raise ValueError(f"Compose for the intended scope. This manifest does not declare {mode} compatibility")
    if not manifest.get("order_deadline_ns"):
        raise ValueError("Compose with an explicit order_deadline_ns for Live")
    validation = native("examples/validate_strategy_manifest", request=request)
    if not validation.get("ok"):
        raise ValueError("Native validator refused the LIVE manifest")
    return request, validation


def native_request(args):
    request, validation = validated_live_request(document(args.input))
    write(use_external(args.output), request)
    return {"request": str(args.output.resolve()), "validation": validation}


def live_account(market, account_id=None, expected_revision=None):
    candidates = [row for row in native("myrmeon-control", "credentials", "status")["accounts"]
                  if row["environment"] == "LIVE" and row["state"] == "CONFIGURED"
                  and all(row[key] == market[key] for key in ("venue", "product"))
                  and (account_id is None or row["account_id"] == account_id)]
    if len(candidates) != 1:
        raise ValueError("Select one configured Live account matching the lane venue and product")
    account = candidates[0]
    if expected_revision is not None and account["revision"] != expected_revision:
        raise ValueError("The configured account revision changed. Review the current account before preparing")
    return account


def private_pg(path):
    config = document(path)
    config = config.get("pg", config)
    if (set(config) - {"host", "port", "user", "password", "database"}
            or not loopback(config.get("host"))
            or type(config.get("port")) is not int or not 0 < config["port"] <= 65535
            or not config.get("user") or config.get("database") in (None, "", "postgres", "template0", "template1")):
        raise ValueError("Use an approved loopback PostgreSQL role and dedicated database in pg config")
    return config


def repair_paper(args):
    if args.lane:
        if any((args.service, args.journal, args.venue)):
            raise ValueError("Use the existing lane or explicitly identify its Service, Journal and SimVenue")
        lane = use_external(args.lane)
        configs = document(lane / "supervisor.json")["components"]
        args.service, args.journal, args.venue = (
            (lane / configs[key]["config"]).resolve(strict=True) for key in ("service", "journal", "venue"))
    if not all((args.service, args.journal, args.venue)):
        raise ValueError("Select the existing Paper lane or its three existing peer configurations")
    if args.output is None:
        args.output = args.service.with_name(args.service.stem + "-recovery.json")
    service = document(args.service)
    journal = document(args.journal)
    venue = document(args.venue)
    domain = service["domain"]
    if service["mode"] != "PAPER" or domain.get("product", "SPOT") != "SPOT" or "adapter" in service["venue"]:
        raise ValueError("Use the closed local Spot Paper Journal and SimVenue for this repair")
    for field in ("boot_file", "ready_file", "status_file", "stop_file"):
        if not Path(service[field]).is_absolute():
            raise ValueError(f"Resolve the existing service.{field} before changing launch paths")
    for role, peer in (("journal", journal), ("venue", venue)):
        local_addr(peer["bind"])
        if (Path(peer["boot_file"]).resolve() != Path(service["boot_file"]).resolve()
                or service[role]["addr"] != peer["bind"] or service[role]["token"] != peer["token"]):
            raise ValueError(f"Existing {role} peer does not match the Service")
    if (venue.get("product", "SPOT") != "SPOT" or venue["timeline"] != service["timeline"]
            or any(venue[key] != domain[key] for key in ("account", "venue", "instrument"))
            or any(venue[key] != service[key] for key in ("base", "quote"))):
        raise ValueError("Existing simulator identity and settlement assets do not match the Service")
    tape = Path(venue["tape_path"])
    if not tape.is_absolute() or not tape.is_file():
        raise ValueError("Provide the existing absolute SimVenue tape path")
    recovery = service.get("recovery", {}).copy()
    pg = private_pg(args.journal)
    if (recovery.get("pg", pg) != pg or recovery.get("venue_tape", str(tape)) != str(tape)):
        raise ValueError("Existing recovery evidence differs from the running lane configuration")
    service["recovery"] = {**recovery, "pg": pg, "venue_tape": str(tape)}
    output = use_external(args.output)
    if output.parent != args.service.resolve().parent:
        raise ValueError("Write the candidate beside the current Service config to preserve relative paths")
    if output.exists():
        if document(output) != service:
            raise ValueError("Review the existing recovery candidate or choose a new output path")
    else:
        write(output, service)
    return {"mode": "PAPER", "service_config": str(output), "risk_domain": domain["risk_domain"]}


def reader_sources(reader, mode):
    if "wire_public_ws" in reader:
        ws = urlsplit(reader["wire_public_ws"])
        if reader["wire_public_ws"] != "OFFICIAL" and (
                ws.scheme not in ("ws", "wss") or not ws.hostname or ws.username or ws.password
                or (ws.scheme == "ws" and not loopback(ws.hostname))):
            raise ValueError("Reader requires WSS or loopback WS without URL credentials")
        if reader.get("wire_protocol") != "polymarket":
            rest = urlsplit(reader.get("wire_rest_base", ""))
            if (rest.scheme not in ("https", "http") or not rest.hostname or rest.username or rest.password
                    or (rest.scheme == "http" and not loopback(rest.hostname))):
                raise ValueError("Choose wire_rest_base explicitly alongside the Binance WebSocket")
            if loopback(ws.hostname) != loopback(rest.hostname):
                raise ValueError("Use both loopback WS and loopback REST for an offline fixture")
        if mode == "LIVE_CONTROLLED" and not loopback(ws.hostname):
            raise ValueError("The controlled lane requires local market sources")
    for field in ("wire_public_addr", "wire_loopback_addr"):
        if field in reader:
            local_addr(reader[field])
    selected = [key for key in ("dataset", "wire_public_ws", "wire_public_addr", "wire_loopback_addr", "fixture")
                if key in reader]
    if len(selected) != 1:
        raise ValueError("Choose one Reader source: file, explicit fixture, WebSocket, or loopback TCP")


def scope_difference(requested, allowed):
    mismatch = []
    for source in requested:
        identity = {key: source[key] for key in ("venue", "product", "instrument")}
        grant = next((row for row in allowed if all(row[key] == val for key, val in identity.items())), None)
        reason = None
        if not grant:
            reason = "UNAUTHORIZED_SOURCE"
        elif source["authorized_scope"] != grant["authorized_scope"]:
            reason = "UNAUTHORIZED_DATA_SCOPE"
        elif source["channel"] not in grant["channels"]:
            reason = "UNAUTHORIZED_CHANNEL"
        if reason:
            mismatch.append({"reason": reason, "requested": {**identity, "channel": source["channel"],
                             "authorized_scope": source["authorized_scope"]}, "authorized": grant})
    if mismatch:
        raise ValueError(json.dumps({"market_source_difference": mismatch}))


def fixture_book(path, symbol):
    """Generate an offline snapshot followed by continuously changing top sizes."""
    with path.open("x", encoding="utf-8", newline="\n") as stream:
        snapshot = {"lastUpdateId": 100, "bids": [["100", "50"], ["99", "30"]], "asks": [["101", "50"], ["102", "50"]]}
        stream.write(json.dumps(snapshot) + "\n")
        start_ms = time.time_ns() // 1_000_000
        for offset in range(1, 5400):
            row = {"e": "depthUpdate", "E": start_ms + offset * 100, "s": symbol,
                   "U": 100 + offset, "u": 100 + offset, "b": [["100", str(50 + offset % 2)]], "a": [["101", "50"]]}
            stream.write(json.dumps(row) + "\n")


def checked_path(raw, base):
    path = base / Path(raw)
    return str(path.resolve(strict=True))


def pin_account_witness(recovery, source_dir):
    """Pin the file bytes once, before reserving any optional output location."""
    if "account_witness" not in recovery:
        if "account_witness_sha256" in recovery or "account_witness_digest_format" in recovery:
            raise ValueError("A recovery account witness pin requires a path")
        return
    raw = recovery["account_witness"]
    if not isinstance(raw, str) or not raw or raw != raw.strip() or "\x00" in raw:
        raise ValueError("Invalid recovery account witness path")
    if recovery.get("account_witness_digest_format", "RAW_BYTES_V1") != "RAW_BYTES_V1":
        raise ValueError("Unsupported recovery account witness digest format")
    path = checked_path(raw, source_dir)
    with Path(path).open("rb") as stream:
        if not stream.peek(1):
            raise ValueError("Empty recovery account witness")
        witness_sha = file_digest(stream, "sha256").hexdigest()
    if recovery.get("account_witness_sha256", witness_sha) != witness_sha:
        raise ValueError("The configured recovery account witness digest changed")
    recovery.update(account_witness=path, account_witness_sha256=witness_sha,
                    account_witness_digest_format="RAW_BYTES_V1")


def authorization_expiry_ns(value):
    """Parse an explicit offset without consulting the host's time zone."""
    eastern = re.fullmatch(r"(\d{4}-\d{2}-\d{2}) (\d{1,2}):([0-5]\d) (AM|PM) (EST|EDT)", value)
    if eastern:
        day, hour, minute, meridiem, zone = eastern.groups()
        if not 1 <= int(hour) <= 12:
            raise argparse.ArgumentTypeError("12-hour authorization time must use an hour from 1 to 12")
        hour24 = int(hour) % 12 + (12 if meridiem == "PM" else 0)
        offset = "-05:00" if zone == "EST" else "-04:00"
        value = f"{day}T{hour24:02d}:{minute}:00{offset}"
    if (not re.fullmatch(r"\d{4}-\d{2}-\d{2}T\d{2}:[0-5]\d:[0-5]\d(?:Z|[+-]\d{2}:[0-5]\d)", value)
            or value.endswith("-00:00")):
        raise argparse.ArgumentTypeError("Specify a numeric UTC offset or Z, or use YYYY-MM-DD h:mm AM/PM EST/EDT")
    try:
        elapsed = datetime.fromisoformat(value) - datetime(1970, 1, 1, tzinfo=timezone.utc)
    except ValueError as error:
        raise argparse.ArgumentTypeError("Invalid authorization date, time or UTC offset") from error
    expiry = (elapsed.days * 86400 + elapsed.seconds) * 1_000_000_000
    if not 0 < expiry <= 2**63 - 1:
        raise argparse.ArgumentTypeError("Authorization expiry must fit a positive UTC Unix nanosecond timestamp")
    return expiry


SINGLE_ACCOUNT_REQUIRED = ("SINGLE_EXECUTION requires a registered Manual account. "
                           "Use live-connect or the desktop order form.")
RETIRED_OPTION = ("--capital-management has been removed. Discard unapproved drafts and regenerate "
                  "the account or strategy preview. Archive the old service files separately.")


def lane_journal_options(spec):
    """Check cross-process prerequisites before creating a lane or contacting an account."""
    journal_options = spec.get("journal", {})
    if not isinstance(journal_options, dict) or journal_options.keys() - {"identity_index", "rolling_prefix"}:
        raise ValueError("Lane journal options are identity_index and rolling_prefix")
    recovery = spec["service"].get("recovery", {})
    checkpoint = recovery.get("economic_checkpoint")
    # Legacy checkpoint files use a separate restore path.
    if not isinstance(checkpoint, dict) or checkpoint.get("enabled") is not True:
        return journal_options
    if spec["mode"] != "PAPER" or recovery.get("ordinary_paper_restart") is not True:
        raise ValueError("Periodic economic checkpoints require PAPER with recovery.ordinary_paper_restart=true")
    if journal_options.get("rolling_prefix") is not True:
        raise ValueError("Periodic economic checkpoints require journal.rolling_prefix=true")
    eviction = checkpoint.get("eviction")
    indexed = checkpoint.get("require_identity_index") is True
    if isinstance(eviction, dict) and eviction.get("enabled") is True and not indexed:
        raise ValueError("Order eviction requires recovery.economic_checkpoint.require_identity_index=true")
    identity = journal_options.get("identity_index")
    if indexed and (not isinstance(identity, dict) or identity.get("enabled") is not True):
        raise ValueError("Indexed economic checkpoints require journal.identity_index.enabled=true")
    return journal_options


def prepare(args):
    lane = use_external(args.lane)
    if lane.exists():
        raise ValueError("Lane already exists. Use start with the existing folder and economic identity")
    spec = document(args.spec)
    if spec["schema"] != "myrmeon-lane/1":
        raise ValueError("Expected schema myrmeon-lane/1")
    mode = spec["mode"]
    if mode not in ("PAPER", *NATIVE_MODE):
        raise ValueError("Select PAPER, LIVE_CONTROLLED or LIVE explicitly")
    if "capital_management" in spec["service"] or hasattr(args, "capital_management"):
        raise ValueError(RETIRED_OPTION)
    journal_options = lane_journal_options(spec)
    grant = spec.get("live_grant", {})
    single_id = getattr(args, "single_execution_id", None)
    if mode == "LIVE":
        require_current_service(spec["service"])
        if single_id is not None or "single_execution" in grant:
            raise ValueError(SINGLE_ACCOUNT_REQUIRED)
    if single_id is not None and not re.fullmatch(r"[A-Za-z0-9_.-]{1,96}", single_id):
        raise ValueError("--single-execution-id requires a stable ID of 1–96 letters, digits, dots, underscores or hyphens")
    expiry_override = getattr(args, "strategy_authorization_expires_at_ns", None)
    if expiry_override is not None:
        grant = {**grant, "expires_at_ns": expiry_override}
    if "expires_at_ns" in grant:
        expiry = grant["expires_at_ns"]
        if mode != "LIVE" or type(expiry) is not int or not 0 < expiry <= 2**63 - 1:
            raise ValueError("Strategy authorization expiry requires Live and a positive signed 64-bit UTC Unix nanosecond timestamp")
    delegation_hours = getattr(args, "delegate_paper_hours", None)
    if delegation_hours is not None and (mode != "PAPER" or delegation_hours <= 0):
        raise ValueError("Paper delegation requires a new PAPER lane and positive hours")
    pg = private_pg(args.pg_config)
    service = spec["service"].copy()
    band = getattr(args, "price_band_bps", None)
    if band is not None:
        if not 0 <= band <= 10_000:
            raise ValueError("--price-band-bps must be between 0 and 10000")
        service["limits"] = {**service["limits"], "price_band_bps": band}
    for key in ("rate_capacity", "rate_refill_per_second"):
        value = getattr(args, key, None)
        if value is not None:
            if not 0 <= value <= (1 << 63) - 1:
                raise ValueError(f"{key} must be a nonnegative signed 64-bit integer")
            service[key] = value
    if service.get("rate_capacity", 50) > 0 and service.get("rate_refill_per_second", 50) == 0:
        raise ValueError("A positive rate capacity requires a positive refill rate")
    domain = service["domain"].copy()
    market = {key: domain[key] for key in ("venue", "product", "instrument")}
    source_dir = args.spec.resolve().parent
    uid = "lane-" + uuid4().hex[:20]
    domain["domain_id"] = domain.get("domain_id") or uid
    domain["risk_domain"] = domain.get("risk_domain") or uid
    if mode == "PAPER":
        domain["account"] = domain.get("account") or uid
    if mode == "LIVE":
        venue = service["venue"].copy()
        configured = {value for value in (domain.get("account"), venue.get("credential_ref"))
                      if value and value != "replace-with-vault-account"}
        if len(configured) > 1 or (args.account and configured and args.account not in configured):
            raise ValueError("Account selection must agree with the prepared lane specification")
        account = live_account(market, args.account or next(iter(configured), None),
                               venue.get("credential_revision") if configured else None)
        domain["account"] = account["account_id"]
        service["venue"] = {**venue, "credential_ref": account["account_id"], "credential_revision": account["revision"]}
    if not re.fullmatch(r"[a-z0-9_-]{1,64}", domain.get("account", "")):
        raise ValueError("Set service.domain.account to the exact local credential account ID")
    principal = spec["principal"]
    worker_request = args.strategy_request or spec.get("worker_request")
    if single_id is not None and not worker_request:
        raise ValueError("Single execution requires a composed contract")
    if mode == "PAPER" and (any("single_execution" in g for g in service.get("execution_authorizations", []))
                            or worker_request and (single_id is None or service.get("execution_authorizations"))):
        raise ValueError("Paper workers require a scoped installation through submit_strategy_plan")
    if mode == "LIVE" and not worker_request:
        # No static authority. Only a private operator can prepare the watched
        # account and the native inspection must still approve its exact opening.
        if (not getattr(args,"manual_operator",False) or grant or principal != "private-operator"
                or service.get("execution_authorizations") != [] or not manual_authority(service)
                or service["execution_risk"].get("account_watch") is not True
                or [row["strategy"] for row in service["allocations"]] != ["desk-tickets"]):
            raise ValueError("Expected a reviewed account opening or a scoped Worker")
    journal_addr, service_addr, sim_addr = ports(3)
    token, control_token = secrets.token_urlsafe(32), secrets.token_urlsafe(32)
    scope = f"{domain['venue']}-{domain['instrument']}"
    common = {"boot_file": str(lane / "boot"), "token": token, "timeline": uid}
    reader = spec["reader"].copy()
    reader_market = {key: reader[key] for key in market}
    declared_channels = reader.pop("channels", [])
    reader_sources(reader, mode)
    allowed_sources = service["market_sources"]
    scope_difference([{**reader_market, "channel": channel, "authorized_scope": reader["authorized_scope"]}
                      for channel in declared_channels], allowed_sources)
    service.update(common, domain=domain, mode=mode, bind=service_addr, control_token=control_token,
                   ready_file=str(lane / "service-ready.json"), status_file=str(lane / "service-status.json"),
                   stop_file=str(lane / "service-stop.json"), logical_run=uid, client_namespace=uid,
                   journal={"addr": journal_addr, "token": token})
    recovery = service.get("recovery", {}).copy()
    pin_account_witness(recovery, source_dir)
    if "approval_file" in recovery:
        recovery["approval_file"] = checked_path(recovery["approval_file"], source_dir)
    recovery["pg"] = pg
    if mode=="LIVE" and getattr(args,"manual_operator",False):
        # Reserve locations in the original digest. Only an independent
        # venue evidence producer may populate them. Missing evidence blocks.
        recovery.setdefault("venue_tape", str(lane/"venue-trades.jsonl"))
        recovery.setdefault("account_witness", str(lane/"venue-account.json"))
    service["recovery"] = recovery
    if service.get("allow_auto_recovery") and "approval_file" not in recovery:
        raise ValueError("Configure an external recovery.approval_file for approved economic recovery")
    journal = {"bind": journal_addr, "token": token, "boot_file": common["boot_file"], "pg": pg,
               "state_dir": str(lane / "journal"), "ready_file": str(lane / "journal-ready.json")}
    journal.update(journal_options)
    configs = {"journal": journal, "service": service, "reader": reader}
    reader.update(common, service_addr=service_addr, ready_file=str(lane / "reader-ready.json"), raw_dir=str(lane / "raw"))
    if "dataset" in reader:
        reader["dataset"] = checked_path(reader["dataset"], source_dir)
    if mode == "PAPER":
        tape = str(lane / "venue-tape.jsonl")
        recovery["venue_tape"] = tape
        service["venue"] = {"addr": sim_addr, "token": token}
        sim = spec["sim_venue"].copy()
        sim.update(common, **market, bind=sim_addr, account=domain["account"], base=service["base"],
                   quote=service["quote"], fee_bps=service["fee_bps"], tape_path=tape,
                   ready_file=str(lane / "venue-ready.json"))
        configs["venue"] = sim
        service["strategy_management"] = {"principal": principal, "managed_strategies": spec["managed_strategies"],
                                          "approvals_file": str(lane / "approvals.json")}
    else:
        if service["venue"]["credential_ref"] != domain["account"] or int(service["venue"]["credential_revision"]) <= 0:
            raise ValueError("Bind service.venue to the same account and a positive credential revision")
        if mode == "LIVE_CONTROLLED":
            local_addr(service["venue"]["addr"])
            if "ca_der" in service["venue"]:
                service["venue"]["ca_der"] = checked_path(service["venue"]["ca_der"], source_dir)
    control = {**common, "control_addr": service_addr, "control_token": control_token, "scope": scope,
               "mode": mode, "principal": principal}
    lane.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(prefix=".myrmeon-config-", dir=lane.parent) as scratch:
        stage = Path(scratch) / "lane"
        stage.mkdir()
        fixture = reader.pop("fixture", None)
        if fixture is not None and fixture != "spot-depth":
            raise ValueError("Unknown offline Reader fixture")
        if fixture == "spot-depth":
            data = "fixture-depth.jsonl"
            fixture_book(stage / data, reader["instrument"])
            reader["dataset"] = str(lane / data)
        if mode == "PAPER" and single_id is not None:
            # Pin only. The ordinary scoped install and activation must still
            # create the managed Worker and supply its independent approval.
            request = (json.load(sys.stdin) if worker_request == "-" else
                       document((source_dir / worker_request).resolve(strict=True)))
            request = request.get("request", request)
            validation = native("examples/validate_strategy_manifest", request=request)
            manifest = request["manifest"]
            if (grant or not validation.get("ok") or "PAPER" not in manifest["mode_compat"]
                    or not manifest.get("order_deadline_ns") or request["execution_scope"] != market
                    or spec["managed_strategies"] != [manifest["strategy_id"]]):
                raise ValueError("Paper single execution requires one validated scoped Paper strategy with a deadline")
            scope_difference(manifest["source_bindings"], allowed_sources)
            digests = {row["name"]: row["sha256"] for row in validation["digests"]["values"]}
            result = dict(manifest_digest=digests["manifest"], program_digest=digests["program"])
            service["execution_authorizations"] = [dict(result,
                schema="myrmeon-strategy-execution-authorization/1", authorization_ref="paper-pin-" + uid,
                strategy_id=manifest["strategy_id"], strategy_version=manifest["strategy_version"],
                auth_generation=1, max_order_deadline_ns=manifest["order_deadline_ns"],
                single_execution=dict(id=single_id, principal=principal, paper_program=request["program"]))]
        elif worker_request:
            request = (json.load(sys.stdin) if worker_request == "-" else
                       document((source_dir / worker_request).resolve(strict=True)))
            if mode == "LIVE":
                request, _ = validated_live_request(request,operator=getattr(args,"manual_operator",False))
            if request["execution_scope"] != market:
                raise ValueError("Worker execution scope must match this lane's venue, product and instrument")
            manifest = request["manifest"]
            strategy = manifest["strategy_id"]
            worker = {**common, **market, "mode": mode, "strategy_id": strategy, "service_addr": service_addr,
                      "logical_run": uid, "manifest": manifest, "program": request["program"],
                      "state_path": str(lane / "worker-state.bin"), "log_path": str(lane / "worker-decisions.jsonl"),
                      "ready_file": str(lane / "worker-ready.json"), "report_path": str(lane / "worker-report.json")}
            configs["worker"] = worker
            scope_difference(manifest["source_bindings"], allowed_sources)
            write(stage / "worker.json", worker)
            result = native("myrmeon-control", "inspect-live-worker" if mode == "LIVE" else "inspect-controlled-worker",
                            str(stage / "worker.json"))
            (stage / "worker.json").unlink()
            if single_id is not None:
                rules = request["program"].get("rules", [])
                if len(rules) != 1 or rules[0].get("when") != {"kind": "ALWAYS"}:
                    raise ValueError("The single-execution contract requires one fixed order action")
                action = rules[0].get("action", {})
                if (action.get("kind") != "PLACE_NATIVE" or action.get("native_order", {}).get("order_type") in ("OCO", "OTO", "OTOCO")
                        or any(action[key].get("kind") != "CONST"
                        for key in ("price", "quantity", "total_pusd") if key in action)
                        or not manifest.get("order_deadline_ns")):
                    raise ValueError("The single-execution contract requires fixed native terms and an order deadline")
            if mode == "LIVE" or manifest.get("order_deadline_ns"):
                max_deadline = grant.get("max_order_deadline_ns", service["order_deadline_ns"])
                reference = grant.get("authorization_ref")
                if (mode == "LIVE" or single_id is not None) and reference in (None, "", "replace-with-approved-reference"):
                    reference = "live-preparation-" + uuid4().hex
                prepared_grant = {"schema": "myrmeon-strategy-execution-authorization/1",
                    "strategy_id": result["strategy_id"], "strategy_version": result["strategy_version"],
                    "manifest_digest": result["manifest_digest"], "program_digest": result["program_digest"],
                    "authorization_ref": reference, "auth_generation": grant.get("auth_generation", 1),
                    "max_order_deadline_ns": max_deadline}
                service["execution_authorizations"] = [prepared_grant]
                if "expires_at_ns" in grant:
                    prepared_grant["expires_at_ns"] = grant["expires_at_ns"]
                if single_id is not None:
                    prepared_grant["single_execution"] = {"id": single_id, "principal": principal}
                if (max_deadline < result["order_deadline_ns"]
                        or (mode == "LIVE" and max_deadline > service["order_deadline_ns"])):
                    raise ValueError("The Worker validity window and reviewed grant must fit the configured lane maximum")
        if mode=="LIVE" and getattr(args,"manual_operator",False):
            for index,row in enumerate(domain.get("spot_instruments",[]),1):
                name=f"reader_route{index}"
                feed=dict(reader,instrument=row["instrument"],ready_file=str(lane/(name+"-ready.json")),
                          raw_dir=str(lane/(name+"-raw")),report_path=str(lane/(name+"-report.json")))
                if domain["product"]=="PREDICTION_CLAIM":
                    feed["polymarket_market"]=service["venue"]["claims"][index]["market"]
                reader_sources(feed,mode)
                configs[name]=feed
        for name, config in configs.items():
            write(stage / f"{name}.json", config)
        reader_check = stage / "reader.json"
        if spec["reader"].get("fixture") == "spot-depth":
            reader_check = stage / "reader-check.json"
            write(reader_check, {**reader, "dataset": str(stage / "fixture-depth.jsonl")})
        parsed = native("myrmeon-control", "validate-lane", str(stage / "service.json"), str(reader_check))
        if reader_check.name == "reader-check.json":
            reader_check.unlink()
        for name in configs:
            if name.startswith("reader_route"):
                other=native("myrmeon-control","validate-lane",str(stage/"service.json"),str(stage/(name+".json")))
                parsed["reader_bindings"].extend(other["reader_bindings"])
        scope_difference(parsed["reader_bindings"], parsed["market_sources"])
        if worker_request and getattr(args,"manual_operator",False) and market["venue"] == "binance":
            for src in manifest["source_bindings"]:
                if not any(all(b.get(k) == src.get(k) for k in ("venue","product","channel","instrument","alias","schema_version"))
                           and src["required_depth"] <= b["required_depth"] for b in parsed["reader_bindings"]):
                    raise ValueError("Strategy binding unavailable on this Binance Reader")
        write(stage / "control.json", control)
        if delegation_hours is not None:
            write(stage / "paper-delegation.json", delegation_binding(
                stage, 1, time.time_ns() + delegation_hours * 3_600_000_000_000))
        write(stage / "approvals.json", {"schema": "myrmeon-mcp-approvals/1", "approvals": []})
        supervision = {}
        if mode == "LIVE" and getattr(args, "manual_operator", False) and "reader" in configs:
            supervision["auto_restart"] = {"components": ["reader"]}
        if "auto_restart" in spec:
            policy = spec["auto_restart"]
            if (not isinstance(policy, dict) or set(policy) - {"components", "max_restarts", "backoff_ms"}
                    or not isinstance(policy.get("components"), list) or not policy["components"]
                    or any(not isinstance(k, str) or k not in configs or k not in ("service", "worker", "reader")
                           for k in policy["components"])
                    or len(set(policy["components"])) != len(policy["components"])
                    or any(type(policy[k]) is not int or not lo <= policy[k] <= hi
                           for k, lo, hi in (("max_restarts", 1, 16), ("backoff_ms", 200, 60000)) if k in policy)):
                raise ValueError("Invalid auto_restart policy or unavailable component")
            supervision["auto_restart"] = policy
        write(stage / "supervisor.json", {**control, **supervision, "schema": "myrmeon-supervised-lane/1", "work_dir": str(lane),
              "scenario": [], "product_lane": True, "report_path": str(lane / "supervisor-report.json"),
              "components": {name: {"program": str(binary(NATIVE_BINS["reader" if name.startswith("reader_route") else name])), "config": str(lane / f"{name}.json"),
                                    "log": str(lane / f"{name}.log")} for name in configs}})
        stage.rename(lane)
    output = {"mode": mode, "scope": parsed["scope"], "risk_domain": domain["risk_domain"], "lane": str(lane),
              "control_config": str(lane / "control.json"), "status_file": service["status_file"],
              "ready_file": service["ready_file"], "approvals_file": str(lane / "approvals.json"),
              "market_sources": parsed["market_sources"], "reader_bindings": parsed["reader_bindings"],
              "sending_limits": {"price_band_bps": service["limits"]["price_band_bps"],
                                 "rate_capacity": service.get("rate_capacity", 50),
                                 "rate_refill_per_second": service.get("rate_refill_per_second", 50),
                                 "lane_order_deadline_ns": service["order_deadline_ns"]}}
    if mode == "LIVE":
        output["account_id"] = domain["account"]
        output["credential_revision"] = service["venue"]["credential_revision"]
        output["timeline"] = uid
    if mode == "LIVE" and worker_request:
        output["strategy_version"] = result["strategy_version"]
        output["sending_limits"]["strategy_order_deadline_ns"] = result["order_deadline_ns"]
        grant_expiry = prepared_grant.get("expires_at_ns")
        if grant_expiry is not None:
            output["sending_limits"]["strategy_authorization_expires_at_ns"] = grant_expiry
    if single_id is not None:
        output["single_contract"] = {"execution_id": single_id, "manifest_digest": result["manifest_digest"],
                                     "program_digest": result["program_digest"]}
        output["single_contract_grant"] = {**output["single_contract"], "lane": control["timeline"]}
    if mode == "PAPER" and single_id is None and spec["managed_strategies"] and "spot-depth" == spec["reader"].get("fixture"):
        source = next(binding for binding in parsed["reader_bindings"] if binding["channel"] == "BOOK_DELTA")
        output["paper_compose"] = compose(spec["managed_strategies"][0], market, source,
                [rule("target-one", compare({"kind": "BASE_FREE"}, "EQ", "0"), "1")])
    return output


def _paper_configuration(lane):
    hashes = {}
    for name in ("service.json", "control.json", "venue.json"):
        with (lane / name).open("rb") as stream:
            hashes[name] = file_digest(stream, "sha256").hexdigest()
    return hashes


def delegation_binding(lane, generation, expiry):
    return {"schema": "myrmeon-paper-install-delegation/1", "configuration": _paper_configuration(lane),
            "auth_generation": generation, "expires_at_ns": expiry}


def delegated_expiry(lane, service, generation, deadline, now):
    path = lane / "paper-delegation.json"
    if not path.exists():
        return None
    delegation = document(path)
    expiry = delegation.get("expires_at_ns")
    if (service["mode"] != "PAPER" or "adapter" in service["venue"]
            or type(expiry) is not int or expiry <= now
            or type(deadline) is not int or not 0 < deadline <= service["order_deadline_ns"]
            or delegation != delegation_binding(lane, generation, expiry)):
        raise ValueError("Paper delegation expired or outside its original configuration, generation or deadline")
    return expiry


@contextmanager
def _selected_approval():
    """Recheck the installed CLI after review and pin selection only for the write."""
    if PROGRAM.parent.name.lower() != "versions":
        try:
            (PROGRAM / "install-manifest.json").lstat()
        except FileNotFoundError:
            yield
            return

    import importlib.util
    if Path(__file__).resolve(strict=True) != PROGRAM / "scripts/Myrmeon.py":
        raise ValueError("Unrecognized installed operator command")
    bridge = PROGRAM / "desktop/bridge"
    spec = importlib.util.spec_from_file_location("operator_selection", bridge / "installed_selection.py")
    selection = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(selection)
    try:
        with selection.selected_dispatch(PROGRAM, bridge / "workbench_bridge.py"):
            yield
    except selection.SelectionError as error:
        raise ValueError("Installation selection unavailable or changed. Review again from the selected version.") from error


def _paper_operator():
    import ctypes
    from ctypes import wintypes

    username = ctypes.create_unicode_buffer(257)
    length = wintypes.DWORD(len(username))
    if not ctypes.windll.advapi32.GetUserNameW(username, ctypes.byref(length)):
        raise ValueError("Unable to identify the local Windows operator")
    return username.value


def _paper_confirm(message):
    import ctypes
    # MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2. No unattended confirmation option.
    return ctypes.windll.user32.MessageBoxW(None, message, "Myrmeon | Paper strategy", 0x124) == 6


@contextmanager
def _paper_approval_lock(lane):
    import msvcrt
    with (lane / ".paper-approval.lock").open("a+b") as lock:
        lock.seek(0)
        msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        yield


def _paper_approvals(store):
    approvals = document(store)
    if approvals.get("schema") != "myrmeon-mcp-approvals/1" or not isinstance(approvals.get("approvals"), list):
        raise ValueError("Invalid Paper approvals store")
    return approvals


def _save_paper_approvals(store, approvals, rows):
    approvals["approvals"].extend(rows)
    with TemporaryDirectory(dir=store.parent) as tmp:
        staged = Path(tmp) / "approvals.json"
        write(staged, approvals)
        os.replace(staged, store)


def _paper_resume_input(args, entry):
    run = {key: entry[key] for key in
           ("strategy_version", "install_id", "manifest_digest", "order_timeline", "execution_scope")}
    preview = dict(operation="resume-paused-strategy", run=run)
    if args.input:
        supplied = json.load(sys.stdin) if args.input == "-" else document(Path(args.input))
        if not isinstance(supplied, dict):
            raise ValueError("Expected a Paper resume review")
        if "gateway_approval_ref" in supplied:
            preview["gateway_approval_ref"] = supplied["gateway_approval_ref"]
        if _desk_digest(supplied) != _desk_digest(preview):
            raise ValueError("Paper resume input differs from the installed strategy")
    elif not args.digest:
        raise ValueError("Paper resume requires the reviewed --digest or an exact --input file")
    if args.gateway_approval_ref is not None:
        if preview.setdefault("gateway_approval_ref", args.gateway_approval_ref) != args.gateway_approval_ref:
            raise ValueError("Conflicting Paper gateway references")
    if "gateway_approval_ref" in preview:
        ref = preview["gateway_approval_ref"]
        if not isinstance(ref, str) or not ref.strip() or len(ref.encode()) > 128:
            raise ValueError("Invalid Paper gateway approval reference")
    return preview


def _paper_resume_review(lane, args, preview, entry, service, control):
    # Ask the running owner to verify the pause, settlement and current writer.
    # The only service calls in this workflow are status and review.
    with TemporaryDirectory() as tmp:
        request_path = Path(tmp) / "review.json"
        write(request_path, preview)
        result = native("myrmeon-control", "--config", str(lane / "control.json"),
                        "--action", "strategy-review", "--strategy", args.strategy,
                        "--command-id", args.command_id, "--request", str(request_path))
    if (not isinstance(result, dict) or result.get("status") != "REVIEWED"
            or result.get("command_id") != args.command_id or result.get("approved") is not False
            or result.get("reason") != "RESUME_APPROVAL_REQUIRED"):
        raise ValueError("Paper resume is not eligible for a new operator approval")
    req = result["request"]
    pause = entry["pause"]
    book = entry["order_timeline"]
    grant = entry["deadline_authorization"]
    gateway = preview.get("gateway_approval_ref")
    version = pause["schema"].removeprefix("myrmeon-paper-pause/")
    if (pause["schema"] != "myrmeon-paper-pause/" + version or version not in ("1", "2", "3", "4")
            or (version != "1") != (gateway is not None)
            or result.get("gateway_required") is not bool(gateway)
            or req["schema"] != "myrmeon-paper-resume/" + version
            or req["control_protocol"] != "myrmeon-strategy-control/1"
            or req["lifecycle_command_id"] != args.command_id
            or req.get("gateway_approval_ref") != gateway
            or any(req[k] != entry[k] for k in
                   ("strategy_id", "install_id", "manifest_digest", "program_digest", "validation_digest"))
            or req["pause_seal"] != pause["seal"] or req["stream_id"] != book["stream_id"]
            or book["account"] != service["domain"]["account"] or book["scope"] != control["scope"]
            or type(req["expected_auth_generation"]) is not int or type(req["target_auth_generation"]) is not int
            or req["target_auth_generation"] != req["expected_auth_generation"] + 1
            or result["digest"] != _desk_digest(req)
            or args.digest is not None and args.digest != result["digest"]
            or result["original_approval_digest"] != entry["approval_content_digest"]
            or result["original_grant_digest"] != _desk_digest(grant)
            or type(result["original_expires_at_ns"]) is not int
            or result["original_expires_at_ns"] != entry["expires_at_ns"]
            or result["original_expires_at_ns"] <= time.time_ns()):
        raise ValueError("Paper installation, original authority or service proof changed")
    return result


def _paper_resume_original(store, review, entry, binding, refs):
    if store.resolve() != store:
        raise ValueError("Paper approval store location changed")
    doc = _paper_approvals(store)
    rows = doc["approvals"]
    if any(not isinstance(row, dict) or row.get("approval_ref") in refs for row in rows):
        raise ValueError("Invalid Paper approval store or reused approval reference")
    def approval(digest, scope, action):
        matches = [row for row in rows if _desk_digest(row) == digest]
        if len(matches) != 1:
            raise ValueError("Original Paper approval is missing or ambiguous")
        item = matches[0]
        ref = item["approval_ref"]
        if (not isinstance(ref, str) or not ref.strip() or sum(row.get("approval_ref") == ref for row in rows) != 1
                or item.get("used", False) is not False
                or not isinstance(item.get("approved_by"), str)
                or item["approved_by"].strip() in ("", "self", "mcp")
                or item["scope"] != scope or item["action"] != action
                or any(item.get(k) != v for k, v in binding.items())):
            raise ValueError("Original Paper approval is missing or changed")
        return item

    previous = entry["pause"].get("previous_resume")
    if previous is None:
        original = deployment = approval(review["original_approval_digest"], "deploy", "submit_strategy_plan")
    else:
        deployment = approval(previous["deployment_digest"], "deploy", "submit_strategy_plan")
        original = approval(review["original_approval_digest"], "resume", "resume_paused_strategy")
        prior = previous["request"]
        expected = dict(deployment["deadline_authorization"], auth_generation=entry["generation"],
                        authorization_ref=original["approval_ref"])
        if (original["digest"] != _desk_digest(prior) or original["deadline_authorization"] != expected
                or prior["target_auth_generation"] != entry["generation"]
                or prior["service_epoch"] != entry["pause"]["service_epoch"]
                or deployment["expires_at_ns"] < original["expires_at_ns"]):
            raise ValueError("Previous Paper resume authority changed")
        if "gateway_approval_ref" in prior:
            gateway = approval(previous["gateway_approval_digest"], "gateway", "resume_shared_paper_strategy")
            if (gateway["approval_ref"] != prior["gateway_approval_ref"]
                    or any(gateway[k] != original[k] for k in ("digest", "deadline_authorization", "expires_at_ns"))):
                raise ValueError("Previous Paper gateway approval changed")
    grant = original["deadline_authorization"]
    if (sha256(original["approval_ref"].encode()).hexdigest() != entry["approval_hash"]
            or deployment["digest"] != entry["validation_digest"]
            or original["expires_at_ns"] != review["original_expires_at_ns"]
            or _desk_digest(grant) != review["original_grant_digest"]
            or any(grant[k] != entry[k] for k in ("strategy_id", "strategy_version", "manifest_digest"))):
        raise ValueError("Original Paper deployment approval is missing or changed")
    return doc


def _approve_paper_resume(args, lane, service, control, store):
    management = service["strategy_management"]
    if (args.delegated_only or args.principal is not None or args.delegate_paper_hours is not None
            or args.release_strategy_stop or not args.command_id or not args.strategy
            or args.strategy not in management["managed_strategies"]):
        raise ValueError("Paper resume requires a local operator, managed --strategy and --command-id")
    configuration = _paper_configuration(lane)
    status = native("myrmeon-control", "--config", str(lane / "control.json"),
                    "--action", "strategy-status", "--strategy", args.strategy)
    if status.get("protocol") != "myrmeon-strategy-control/1" or status.get("status") != "OK":
        raise ValueError("Trusted Paper strategy status unavailable")
    if not isinstance(status.get("strategies"), list) or len(status["strategies"]) != 1:
        raise ValueError("No unique installed Paper strategy")
    entry = status["strategies"][0]
    if (entry["strategy_id"] != args.strategy or entry["stage"] != "PAUSED"
            or entry.get("stopped") is not True or entry.get("authorization_expired") is not False
            or entry["management_principal"] != management["principal"]):
        raise ValueError("A verified, unexpired Paper pause is required")
    preview = _paper_resume_input(args, entry)
    review = _paper_resume_review(lane, args, preview, entry, service, control)
    req = review["request"]
    ref = "paper-resume-" + uuid4().hex
    gateway = preview.get("gateway_approval_ref")
    binding = dict(mode="PAPER", principal=management["principal"], lane_scope=control["scope"],
                   risk_domain=service["domain"]["risk_domain"])
    if gateway == ref:
        raise ValueError("Separate Paper gateway approval required")
    refs = [ref] if gateway is None else [ref, gateway]
    _paper_resume_original(store, review, entry, binding, refs)
    approver = _paper_operator()
    # The Service uses the receipt deadline as the resumed execution lease.
    # Carry the original instant without shortening or extending the run.
    expiry = review["original_expires_at_ns"]
    seconds, nanos = divmod(expiry, 1_000_000_000)
    utc = datetime.fromtimestamp(seconds, timezone.utc)
    grant = dict(entry["deadline_authorization"], authorization_ref=ref,
                 auth_generation=req["target_auth_generation"])
    details = json.dumps(dict(strategy=args.strategy, version=entry["strategy_version"],
                              installation=entry["install_id"], account=service["domain"]["account"],
                              scope=entry["execution_scope"], principal=binding["principal"],
                              command=args.command_id, service_epoch=req["service_epoch"],
                              target_generation=grant["auth_generation"],
                              max_order_deadline_ns=grant["max_order_deadline_ns"],
                              original_expiry=f"{utc:%Y-%m-%d %H:%M:%S}.{nanos:09d} UTC",
                              original_expires_at_ns=expiry,
                              digest=review["digest"], gateway_approval_ref=gateway), indent=2, ensure_ascii=True)
    if not _paper_confirm("Approve one request to resume this paused PAPER strategy Worker?\n\n" + details):
        return {"status": "CANCELLED"}
    rows = [dict(binding, approval_ref=ref, scope="resume", action="resume_paused_strategy",
                 approved_by=approver, digest=review["digest"], expires_at_ns=expiry,
                 deadline_authorization=grant)]
    if gateway is not None:
        if not _paper_confirm("Also approve the shared PAPER Gateway for this strategy only?\n\n" + details):
            return {"status": "CANCELLED"}
        rows.append(dict(rows[0], approval_ref=gateway, scope="gateway", action="resume_shared_paper_strategy"))
    with _paper_approval_lock(lane):
        confirmed = _paper_resume_review(lane, args, preview, entry, service, control)
        doc = _paper_resume_original(store, confirmed, entry, binding, refs)
        if (confirmed["digest"] != review["digest"] or expiry <= time.time_ns()
                or _paper_configuration(lane) != configuration):
            raise ValueError("Paper resume review expired or changed")
        with _selected_approval():
            _save_paper_approvals(store, doc, rows)
    result = dict(status="APPROVED", approval_ref=ref, command_id=args.command_id,
                  digest=review["digest"], expires_at_ns=expiry)
    if gateway is not None:
        result["gateway_approval_ref"] = gateway
    return result


def approve_paper(args):
    """Issue a Paper install or a separately reviewed, operator-only resume."""
    lane = args.lane.resolve(strict=True)
    service = document(lane / "service.json")
    control = document(lane / "control.json")
    if service["mode"] != "PAPER" or control["mode"] != "PAPER":
        raise ValueError("Paper approval requires a Paper lane")
    management = service["strategy_management"]
    store = lane / "approvals.json"
    if Path(management["approvals_file"]).resolve() != store or management["principal"] != control["principal"]:
        raise ValueError("Paper management configuration mismatch")
    if getattr(args, "resume_paused_strategy", False):
        return _approve_paper_resume(args, lane, service, control, store)
    if not args.input or any(getattr(args, key, None) is not None
                             for key in ("strategy", "command_id", "digest", "gateway_approval_ref")):
        raise ValueError("Paper installation requires --input without resume options")
    supplied = json.load(sys.stdin) if args.input == "-" else document(Path(args.input))
    request = supplied.get("request", supplied)
    result = native("examples/validate_strategy_manifest", request=request)
    if not result.get("ok"):
        raise ValueError("Native validator rejected the Paper request")
    manifest = request["manifest"]
    sid, version = manifest["strategy_id"], manifest["strategy_version"]
    domain = service["domain"]
    if (sid not in management["managed_strategies"] or "PAPER" not in manifest["mode_compat"]
            or any(request["execution_scope"][key] != domain[key] for key in ("venue","product","instrument"))):
        raise ValueError("Strategy outside the configured Paper scope")
    digest = result["validation_digest"]
    manifest_sha = next(row["sha256"] for row in result["digests"]["values"] if row["name"] == "manifest")
    for pin in service.get("execution_authorizations", []):
        if pin.get("single_execution") and (pin["manifest_digest"] != manifest_sha
                or pin["program_digest"] != next(r["sha256"] for r in result["digests"]["values"] if r["name"] == "program")):
            raise ValueError("Paper strategy differs from the prepared single execution")
    status_args = ("myrmeon-control", "--config", str(lane / "control.json"), "--action", "status")
    if args.delegated_only and (args.principal != management["principal"] or not (lane / "paper-delegation.json").is_file()):
        raise ValueError("No Paper delegation for the connected principal")
    status = native(*status_args)
    if status.get("stopped") or status.get("gateway_stopped") or not status.get("economic_restore_complete"):
        raise ValueError("Paper lane is stopped or recovery is incomplete")
    generation = status["auth_generation"]
    strategy_args = (*status_args[:-1], "strategy-status", "--strategy", sid)
    current = native(*strategy_args)
    if current.get("protocol") != "myrmeon-strategy-control/1" or current.get("status") != "OK":
        raise ValueError("Trusted Paper strategy status unavailable")
    prior = current["strategies"][0] if current["strategies"] else None
    def replacement_identity(entry):
        return tuple(entry.get(key) for key in ("strategy_version", "validation_digest", "install_id",
                                               "scoped_stop_command_id")) if entry else None
    identity = replacement_identity(prior)
    if prior and (args.delegated_only or not args.release_strategy_stop):
        raise ValueError("Replacement requires local approval to release the current scoped STOP")
    if prior and (prior["strategy_version"] == version or not prior.get("scoped_stop_command_id")
                  or not prior.get("stopped")):
        raise ValueError("Replacement requires a new version and a confirmed scoped STOP")
    if not prior and args.release_strategy_stop:
        raise ValueError("The scoped STOP release requires an installed strategy")
    now = time.time_ns()
    try:
        expiry = None if prior else delegated_expiry(lane, service, generation, manifest["order_deadline_ns"], now)
    except ValueError:
        if args.delegated_only:
            raise
        expiry = None
    if args.delegated_only and expiry is None:
        raise ValueError("A valid first-install Paper delegation is required")
    approver = "delegated-paper-lane" if expiry is not None else _paper_operator()
    ref = "paper-" + uuid4().hex
    row = dict(approval_ref=ref, scope="deploy", action="submit_strategy_plan", mode="PAPER",
               approved_by=approver, principal=management["principal"], risk_domain=domain["risk_domain"],
               lane_scope=control["scope"], digest=digest, deadline_authorization=dict(
                   schema="myrmeon-strategy-execution-authorization/1", authorization_ref=ref+"-deadline",
                   strategy_id=sid, strategy_version=version, manifest_digest=manifest_sha,
                   max_order_deadline_ns=manifest["order_deadline_ns"], auth_generation=generation))
    allocation = [a for a in service["allocations"] if a["strategy"] == sid]
    authorization = "Authorize installation and activation in PAPER simulation?"
    if prior:
        row.update(replaces_validation_digest=prior["validation_digest"],
                   releases_stop_command_id=prior["scoped_stop_command_id"])
        authorization = ("Authorize replacement and release of this strategy's scoped STOP in PAPER simulation?\n\n"
                         + json.dumps(dict(previous_version=prior["strategy_version"],
                                           previous_validation_digest=row["replaces_validation_digest"],
                                           scoped_stop_command_id=row["releases_stop_command_id"]), indent=2))
    message = (authorization + "\n\n" +
               json.dumps(dict(strategy=sid, version=version, account=domain["account"], scope=control["scope"],
                               principal=row["principal"], allocation=allocation, deadline_ns=manifest["order_deadline_ns"],
                               generation=generation, validation_digest=digest), indent=2, ensure_ascii=True))
    configuration = delegation_binding(lane, generation, 0)["configuration"]
    hours = args.delegate_paper_hours
    if hours is not None:
        if hours <= 0 or prior or (lane / "paper-delegation.json").exists() or "adapter" in service["venue"]:
            raise ValueError("Delegation setup requires positive hours and an undelegated SimVenue lane")
        message += ("\n\nAlso delegate subsequent first installs to this principal for " + str(hours)
                    + " hours, for these strategies and existing allocations only:\n"
                    + json.dumps(management["managed_strategies"], ensure_ascii=True)
                    + "\nMaximum order lifetime (ns): " + str(service["order_deadline_ns"])
                    + "\nAllocations: " + json.dumps(service["allocations"], ensure_ascii=True))
    if expiry is None and not _paper_confirm(message):
        return {"status": "CANCELLED"}
    with _paper_approval_lock(lane):
        updated = native(*status_args)
        entries = native(*strategy_args).get("strategies")
        if (updated["auth_generation"] != generation or updated.get("stopped") or updated.get("gateway_stopped")
                or not updated.get("economic_restore_complete") or not isinstance(entries, list)
                or replacement_identity(entries[0] if entries else None) != identity
                or delegation_binding(lane, generation, 0)["configuration"] != configuration):
            raise ValueError("The lane, installed version or scoped STOP changed during Paper approval")
        approvals = _paper_approvals(store)
        row["expires_at_ns"] = time.time_ns() + 300_000_000_000
        if expiry is not None:
            if delegated_expiry(lane, service, generation, manifest["order_deadline_ns"], time.time_ns()) != expiry:
                raise ValueError("Paper delegation changed")
            row["approved_by"] = "delegated-paper-lane"
            row["expires_at_ns"] = min(row["expires_at_ns"], expiry)
        with _selected_approval():
            if hours is not None:
                write(lane / "paper-delegation.json", delegation_binding(
                    lane, generation, time.time_ns() + hours * 3_600_000_000_000))
            _save_paper_approvals(store, approvals, [row])
    return {"status": "APPROVED", "approval_ref": ref, "expires_at_ns": row["expires_at_ns"]}


def stop_lane(lane, config, command_id, reason):
    sys.dont_write_bytecode = True
    sys.path.insert(0, str(PROGRAM / "mcp"))
    from myrmeon_mcp_ledger import atomic_write_text, file_lock

    explicit = command_id is not None
    key = sha256((("explicit:" + command_id) if explicit else ("reason:" + reason)).encode("utf-8")).hexdigest()
    folder = lane / "stop-commands"
    folder.mkdir(exist_ok=True)
    path = folder / (key + ".json")
    with file_lock(folder / ".lock"):
        prior = document(path) if path.is_file() else {}
        command_id = command_id or prior.get("command_id")
        if prior and prior["reason"] != reason:
            raise ValueError("STOP command ID was issued with a different reason")
        if prior.get("reply", {}).get("durable_ack"):
            try:
                status = native("myrmeon-control", "--config", config, "--action", "status")
            except ValueError:
                status = {}
            if explicit or "stopped" not in status or status["stopped"] or status.get("gateway_stopped"):
                return {**prior["reply"], "idempotent_replay": True}
            command_id = None
        command_id = command_id or "stop-" + uuid4().hex
        record = {"command_id": command_id, "reason": reason}
        atomic_write_text(path, json.dumps(record))
        reply = native("myrmeon-control", "--config", config, "--action", "stop",
                       "--command-id", command_id, "--reason", reason)
        atomic_write_text(path, json.dumps({**record, "reply": reply}))
        return reply


REINITIALIZE_REQUIRED = ("REINITIALIZE_REQUIRED 旧服务须先核对并离线备份。未交易的 Polymarket 账户可在本机向导中归档旧服务，保留原钱包并重新确认开户。"
                         " / Reconcile and back up the old service offline. For an unused Polymarket account, archive the old service in local setup and review a fresh opening with the same wallet.")


def require_current_service(service):
    grants = service.get("execution_authorizations", [])
    if (service.get("mode", "LIVE") == "LIVE" and service.get("account_schema") != "myrmeon-account/2"
            or "capital_management" in service
            or (service.get("execution_risk") or {}).get("manual_operator") == "personal-order-v1"
            or not isinstance(grants, list)
            or any(not isinstance(g, dict) or "single_execution" in g or g.get("strategy_id") == "desk-tickets"
                   for g in grants)):
        raise ValueError(REINITIALIZE_REQUIRED)


def review_components(service, inspection):
    """Cross-check the native inspection of the original document, never infer rights from absence."""
    require_current_service(service)
    fields = {"manual_operator", "strategy_grants", "funding_source", "required_components"}
    if not fields.issubset(inspection) or "capital_management" in inspection:
        raise ValueError("Incompatible Live inspection. Use matching runtime and bridge versions")
    grants = service.get("execution_authorizations", [])
    operator = service.get("execution_risk", {}).get("manual_operator")
    source = inspection["funding_source"]
    projected = inspection["strategy_grants"]
    if (operator != inspection["manual_operator"]
            or not isinstance(grants, list) or not isinstance(projected, list)
            or len(grants) != len(projected)):
        raise ValueError("Original Live identity mismatch")
    expected = {"journal", "reader", "service"}
    if grants:
        if source is not None or operator == "private-operator":
            raise ValueError("Static grant identity mismatch")
        fields = ("strategy_id", "strategy_version", "manifest_digest", "program_digest", "authorization_ref",
                  "max_order_deadline_ns", "auth_generation", "expires_at_ns")
        for original, reviewed in zip(grants, projected):
            if (not isinstance(original, dict) or not isinstance(reviewed, dict) or not original.get("strategy_id")
                    or any(original.get(key) != reviewed.get(key) for key in fields)
                    or reviewed.get("single_execution_id") is not None):
                raise ValueError("Static grant scope mismatch")
        expected.add("worker")
    elif source != "desk-tickets" or not manual_authority(service):
        raise ValueError(REINITIALIZE_REQUIRED)
    components = inspection["required_components"]
    if not isinstance(components, list) or len(components) != len(expected) or set(components) != expected:
        raise ValueError("Inconsistent approved components")
    if operator:
        for index, _ in enumerate(service.get("domain", {}).get("spot_instruments", []), 1):
            expected.add(f"reader_route{index}")
    return expected


def component_program(name):
    return Path(binary(NATIVE_BINS["reader" if name.startswith("reader_route") else name]))


def validate_supervisor(lane, cfg, expected):
    if (set(cfg["components"]) != expected or Path(cfg["work_dir"]) != lane
            or Path(cfg["report_path"]) != lane / "supervisor-report.json"):
        raise ValueError("Unexpected original supervisor configuration")
    for name, component in cfg["components"].items():
        if (component["config"] != str(lane / (name + ".json"))
                or component["program"] != str(component_program(name))):
            raise ValueError("Original component binding changed")


def recovery_supervisor(lane, cfg, expected):
    """Rebind only the recovery copy. A previous program version need not exist."""
    from copy import deepcopy
    restored = deepcopy(cfg)
    if set(cfg["components"]) != expected:
        raise ValueError("Unexpected original supervisor components")
    saved = Path(cfg["components"]["service"]["program"])
    if saved != component_program("service"):
        prior_bin = saved.parent
        if not prior_bin.is_absolute() or prior_bin.name != "bin" or ".." in prior_bin.parts:
            raise ValueError("Unexpected original program directory. Review the original account before recovery")
        for name, component in restored["components"].items():
            program = component_program(name)
            if component["program"] != str(prior_bin / program.name):
                raise ValueError("Mixed or unexpected original component paths. Review the original account before recovery")
            component["program"] = str(program)
    validate_supervisor(lane, restored, expected)
    return restored


def inspect_components(lane, service, *, timeout=45):
    inspection = native("myrmeon-control", "credentials", "inspect-live", timeout=timeout,
                        request={"service_config": str(lane / "service.json")})
    return review_components(service, inspection)


def lane_command(args):
    lane = args.lane.resolve(strict=True)
    config = str(lane / "control.json")
    name = args.command
    if name == "start":
        if document(lane / "service.json")["mode"] == "LIVE":
            launch_components(lane)
        return subprocess.call([binary("myrmeon-supervisor"), "--config", str(lane / "supervisor.json")])
    if name == "stop":
        reply = stop_lane(lane, config, args.command_id, args.reason)
        print(json.dumps(reply))
        return 0 if reply.get("durable_ack") and reply.get("memory_gate_closed") else 2
    if name == "recover":
        options = ("--approval", args.approval) if args.approval else ()
        reply = native("myrmeon-control", "--config", config, "--action", "recover", *options)
        print(json.dumps(reply))
        return 0 if reply.get("status") == "RECOVERED" else 2
    if name == "status":
        report_path = lane / "supervisor-report.json"
        report = document(report_path) if report_path.exists() else {"state": "PREPARED"}
        try:
            report["control"] = native("myrmeon-control", "--config", config, "--action", "status")
        except ValueError as error:
            report["control_unavailable"] = str(error)
        return report
    if name == "shutdown":
        report_path = lane / "supervisor-report.json"
        report = document(report_path)
        if report.get("state") == "EXITED":
            return report
        request = {"launch_id": report["launch_id"], "command_id": uuid4().hex}
        temporary = lane / (".shutdown-" + request["command_id"])
        write(temporary, request)
        os.replace(temporary, lane / "supervisor-shutdown.json")
        deadline = time.monotonic() + 35
        while time.monotonic() < deadline:
            try:
                report = document(report_path)
            except PermissionError:
                time.sleep(.2)
                continue
            if report.get("launch_id") != request["launch_id"]:
                raise ValueError("Supervisor changed during shutdown. Check the original launch")
            if report.get("shutdown_command_id") == request["command_id"]:
                if report["state"] == "EXITED":
                    return report
                reason = report.get("shutdown_reason")
                if report["state"] == "SHUTDOWN_UNCONFIRMED":
                    detail = f" (Service result: {reason})" if reason else ""
                    raise ValueError("SHUTDOWN_UNCONFIRMED" + detail
                                     + ". Check the original Supervisor and its components before restarting")
                raise ValueError(reason or report["state"])
            time.sleep(.2)
        raise ValueError("Shutdown unconfirmed. Check the Supervisor and retain the lane's economic files")
    service_path = lane / "service.json"
    service = document(service_path)
    if service["mode"] != "LIVE":
        raise ValueError("This credential action requires a LIVE lane")
    lane_request = {"service_config": str(service_path)}
    account = {"account_id": service["domain"]["account"], "expected_revision": service["venue"]["credential_revision"]}
    if name == "live-verify":
        return native("myrmeon-control", "credentials", "verify", request=account)
    require_current_service(service)
    inspection = native("myrmeon-control", "credentials", "inspect-live", request=lane_request)
    expected = review_components(service, inspection)

    def inspect_worker():
        validate_supervisor(lane, document(lane / "supervisor.json"), expected)
        if not inspection["strategy_grants"]:
            if (lane / "worker.json").exists():
                raise ValueError("Unexpected static Worker on an account without strategy grants")
            return None
        return native("myrmeon-control", "inspect-live-worker", str(lane / "worker.json"))

    worker = inspect_worker()
    if worker is not None:
        grants = inspection["strategy_grants"]
        exact = ("strategy_id", "strategy_version", "manifest_digest", "program_digest")
        if not any(all(grant[key] == worker[key] for key in exact)
                   and grant["max_order_deadline_ns"] >= worker["order_deadline_ns"] for grant in grants):
            raise ValueError("Worker manifest or program no longer matches the reviewed grant")
        scope_difference(worker["source_bindings"], service["market_sources"])
    recovery = service.get("recovery", {})
    summary = {"lane": inspection, "worker": worker, "credential_revision": account["expected_revision"],
               "domain": service["domain"], "capital": service["capital"], "limits": service["limits"],
               "opening_balances": service["balances"], "allocations": service["allocations"],
               "market_sources": service["market_sources"], "recovery": {
                   "journal_configured": "pg" in recovery, "account_witness": recovery.get("account_witness"),
                   "account_witness_sha256": recovery.get("account_witness_sha256"),
                   "account_witness_digest_format": recovery.get("account_witness_digest_format"),
                   "approval_file": recovery.get("approval_file")}}
    review_file = lane / "live-review.json"
    if name == "live-inspect":
        with TemporaryDirectory(prefix=".live-review-", dir=lane) as scratch:
            staged = Path(scratch) / review_file.name
            write(staged, summary)
            os.replace(staged, review_file)
        return summary
    if args.reviewed_sha256 is None:
        if not review_file.is_file() or document(review_file) != summary:
            raise ValueError("The stored Live review is missing or changed. Run live-inspect to review the current lane")
        import ctypes
        zh = os.name == "nt" and ctypes.windll.kernel32.GetUserDefaultUILanguage() & 1023 == 4
        detail = None if worker is None else document(lane / "worker.json")
        if not local_live_confirm(live_review_text(summary, detail, zh), zh):
            return {"status": "CANCELLED"}
    elif args.reviewed_sha256 != inspection["lane_sha256"]:
        raise ValueError("Live lane changed between inspection and authorization")
    with TemporaryDirectory(prefix=".live-review-", dir=lane) as scratch:
        snapshot = Path(scratch) / "service.json"
        write(snapshot, service)
        frozen = {"service_config": str(snapshot)}
        reviewed = native("myrmeon-control", "credentials", "inspect-live", request=frozen)
        if (reviewed != inspection or native("myrmeon-control", "credentials", "inspect-live", request=lane_request) != inspection
                or inspect_worker() != worker):
            raise ValueError("Live lane changed between inspection and authorization")
        if getattr(args, "initial_or_same", False):
            account["initial_or_same"] = True
        with _selected_approval():
            return native("myrmeon-control", "credentials", "authorize-live", request={**frozen, **account})


CAPITAL_ACTIONS = {"allocate": "ALLOCATE", "split": "SPLIT", "topup": "ADD_PRINCIPAL",
                   "activate": "ACTIVATE_CONTRACT", "submit-single-contract": "ACTIVATE_CONTRACT"}


def capital_member(raw):
    if not isinstance(raw, dict) or not isinstance(raw.get("request"), dict):
        raise ValueError("Capital review requires a lane object and a request object")
    member = raw.copy()
    lane = Path(member.pop("lane")).resolve(strict=True)
    return {**member, "service_config": str(lane / "service.json"), "control_config": str(lane / "control.json")}


def _position_transfer_terms(value):
    """Validate the optional position_transfer declaration of a continuous contract."""
    if (not isinstance(value, dict) or set(value) != {"sources"} or not isinstance(value["sources"], list)
            or not 1 <= len(value["sources"]) <= 8):
        raise ValueError("position_transfer requires 1 to 8 explicit source books")
    seen, rows = set(), []
    for row in value["sources"]:
        if not isinstance(row, dict) or set(row) != {"source", "quantity"}:
            raise ValueError("Each position_transfer source requires source and quantity")
        name, quantity = row["source"], row["quantity"]
        if not isinstance(name, str) or not re.fullmatch(r"[A-Za-z0-9._:-]{1,128}", name) or name in seen:
            raise ValueError("Invalid or duplicate position_transfer source")
        if (not isinstance(quantity, str)
                or not re.fullmatch(r"(?:0|[1-9][0-9]{0,17})(?:[.][0-9]{1,8})?", quantity)
                or decimal_cash(quantity) <= 0):
            raise ValueError("position_transfer quantity must be a positive fixed-point decimal")
        seen.add(name)
        rows.append(dict(source=name, quantity=format(decimal_cash(quantity).normalize(), "f")))
    return dict(sources=rows)


def _continuous_permissions(intent, zh, *, shared_cash=True):
    shared = ("可在授权、预占和风控限额内使用账户可用资金。" if zh else
              "Use free account funds within the approved limits after reservations and risk checks.")
    if intent.get("restart_policy_v1") == "RESUME_IF_RUNNING":
        restart = ("允许服务重启后自动续跑重启前正在运行且核验通过的本策略。" if zh else
                   "Allow this strategy to resume automatically after a Service restart if running before and verified again.")
    else:
        restart = "服务重启后本策略保持停止。" if zh else "Keep this strategy stopped after a Service restart."
    if not shared_cash:
        shared = ("仅可使用本分账内的资金。" if zh else "Cash is limited to this strategy book.")
    return shared + "\n" + restart


def capital_contract(request, mode, *, desk_limits=None, account_task=None, legacy_shared=False,
                     add_strategy_grant_sha256=None):
    identity = {"grant_id", "grant_generation", "command_id", "allocation_id", "contract_id", "generation", "expires_at_ms", "kind"}
    if set(request) - identity - {"strategy_request", "execution_id", "wind_down", "personal_symbol_v1", "position_transfer", "restart_policy_v1"} or not identity <= set(request):
        raise ValueError("Provide the grant, command, allocation and contract identity, expiry and composed strategy request")
    kind = request["kind"]
    if kind == "SINGLE_EXECUTION" and mode != "LIVE_CONTROLLED":
        raise ValueError(SINGLE_ACCOUNT_REQUIRED)
    execution_id = request.get("execution_id")
    if kind not in ("CONTINUOUS", "SINGLE_EXECUTION") or (kind == "SINGLE_EXECUTION") != (execution_id is not None):
        raise ValueError("Supply execution_id for a SINGLE_EXECUTION contract")
    strategy, validation = validated_live_request(request["strategy_request"], mode, operator=desk_limits is not None)
    digests = {entry["name"]: entry["sha256"] for entry in validation["digests"]["values"]}
    manifest = strategy["manifest"]
    definition = {"instrument": strategy["execution_scope"]["instrument"], "manifest": manifest, "program": strategy["program"]}
    if account_task is not None:
        if desk_limits is None or kind != "CONTINUOUS":
            raise ValueError("Account funds require a reviewed continuous desk strategy")
        definition["account_task_v1"] = _desk_label(account_task)
    if add_strategy_grant_sha256 is not None:
        if (account_task is None or request["generation"] != 1 or "position_transfer" in request
                or not re.fullmatch("[0-9a-f]{64}", add_strategy_grant_sha256)):
            raise ValueError("Only a new account-funded strategy can join a reviewed task")
        definition["add_strategy_v1"] = dict(grant_sha256=add_strategy_grant_sha256,
                                             task_id=account_task, strategy_id=manifest["strategy_id"])
    if kind == "CONTINUOUS" and (desk_limits is None or account_task is not None or legacy_shared):
        definition["shared_quote_v1"] = "ACCOUNT_FREE"
    if "restart_policy_v1" in request:
        if kind != "CONTINUOUS" or request["restart_policy_v1"] != "RESUME_IF_RUNNING":
            raise ValueError("Invalid continuous contract restart permission")
        definition["restart_policy_v1"] = request["restart_policy_v1"]
    if desk_limits is not None:
        if set(desk_limits) != {"max_order"} or decimal_cash(desk_limits["max_order"]) <= 0:
            raise ValueError("A desk contract requires only a positive max_order")
        definition["desk_limits_v2"] = desk_limits
    if "personal_symbol_v1" in request:
        definition["personal_symbol_v1"]=request["personal_symbol_v1"]
    if "wind_down" in request:
        if kind!="CONTINUOUS":
            raise ValueError("Exit rules require a continuous contract")
        manual_settings(dict(service=dict(domain=strategy["execution_scope"]),live_grant={}),strategy,request["wind_down"])
        definition["manual_exit"]=request["wind_down"]
    if "position_transfer" in request:
        if kind != "CONTINUOUS":
            raise ValueError("Position transfer requires a continuous contract")
        definition["position_transfer"] = _position_transfer_terms(request["position_transfer"])
    canonical = json.dumps(definition, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    context = ("grant_id", "grant_generation", "command_id")
    return {**{key: request[key] for key in context}, "contract": {
        **{key: request[key] for key in sorted(identity - set(context))},
        "strategy_id": manifest["strategy_id"], "execution_id": execution_id, "definition": definition,
        "manifest_digest": digests["manifest"], "program_digest": digests["program"],
        "config_digest": sha256(canonical.encode("utf-8")).hexdigest(),
    }}


def capital_command(args):
    action = args.capital_action
    if args.input == "-":
        request = json.load(sys.stdin)
    else:
        request = document(Path(args.input)) if args.input else {}
    if not isinstance(request, dict):
        raise ValueError("Expected a JSON object for capital management")
    if action == "grant":
        if (set(request) - {"replace_expired"} != {"batch_id", "asset_limits", "lanes"}
                or not isinstance(request["lanes"], list) or not 1 <= len(request["lanes"]) <= 32):
            raise ValueError("Provide a batch_id, asset_limits and 1 to 32 explicit lane shares")

        def grant_request(raw):
            if (not isinstance(raw, dict) or not isinstance(raw.get("expires_at"), str)
                    or {"expires_at_ms", "action", "grant_id", "credential_binding", "principal"} & raw.keys()):
                raise ValueError("Specify expires_at with a time zone. The batch determines action and grant ID")
            command = raw.copy()
            try:
                expiry = authorization_expiry_ns(command.pop("expires_at")) // 1_000_000
            except argparse.ArgumentTypeError as error:
                raise ValueError(str(error)) from error
            return dict(command, action="AUTHORIZE", grant_id=request["batch_id"], expires_at_ms=expiry)

        members = []
        for raw in request["lanes"]:
            member = capital_member(raw)
            members.append(dict(member, request=grant_request(member["request"])))
        bundle = dict(request, lanes=members)
        if "replace_expired" in request:
            if len(members) != 1:
                raise ValueError("An expired renewal requires a single account")
            old = grant_request(request["replace_expired"])
            new = members[0]["request"]
            if (not old.get("command_id") or old["command_id"] == new.get("command_id")
                    or old.get("grant_generation") != new.get("grant_generation")
                    or old["expires_at_ms"] >= new["expires_at_ms"]):
                raise ValueError("Supply the original expired renewal and review the same generation")
            old.setdefault("instruments", [members[0]["instrument"]])
            bundle["replace_expired"] = dict(command_id=old["command_id"], expires_at_ms=old["expires_at_ms"],
                                              request=old)
        return native("myrmeon-control", "capital", "grant", request=bundle, timeout=15 + 11 * len(members))
    if action == "revoke":
        member = capital_member(request)
        if "action" in member["request"]:
            raise ValueError("The command determines the revocation action")
        return native("myrmeon-control", "capital", "revoke", request={**member, "request": {**member["request"], "action": "REVOKE"}})
    if action == "delegate":
        output = use_external(args.output)
        if output.exists():
            raise ValueError("Choose a new private capability output path")
        if "expires_at_ms" in request:
            raise ValueError("Specify expires_at with an explicit time zone")
        try:
            expiry_ms = authorization_expiry_ns(request.pop("expires_at")) // 1_000_000
        except argparse.ArgumentTypeError as error:
            raise ValueError(str(error)) from error
        capability = {"allocation_ids": [], "instruments": [], **request, "expires_at_ms": expiry_ms}
        lane = args.lane.resolve(strict=True)
        issued = native("myrmeon-control", "capital", "delegate", request={"service_config": str(lane / "service.json"),
                                                                             "capability": capability})
        write(output, issued)
        return {"status": "OK", "capability_file": str(output), "task_id": issued["task_id"], "timeline": issued["timeline"],
                "grant_id": issued["grant_id"], "grant_generation": issued["grant_generation"]}
    scoped = args.capability is not None
    if scoped and args.principal is not None:
        raise ValueError("The capability carries the trusted principal")
    if not scoped and not args.principal:
        raise ValueError("Use a private capability or specify the local operator's approved principal")
    if scoped:
        path_capability = args.capability.resolve(strict=True)
        endpoint = ("--action", "capital-scoped", "--capability", str(path_capability))
        native_mode = document(path_capability)["mode"]
        scratch_root = None
    else:
        lane = args.lane.resolve(strict=True)
        endpoint = ("--config", str(lane / "control.json"), "--action", "capital", "--principal", args.principal)
        native_mode = document(lane / "control.json")["mode"]
        scratch_root = lane
    activation = None
    if action == "status":
        request = {"action": "STATUS", "grant_id": args.grant_id, "grant_generation": args.grant_generation}
        if args.execution_id:
            request["execution_id"] = args.execution_id
    else:
        if "action" in request:
            raise ValueError("The capital subcommand determines the native action")
        if action in ("activate", "submit-single-contract"):
            if action == "submit-single-contract" and native_mode != "LIVE_CONTROLLED":
                raise ValueError(SINGLE_ACCOUNT_REQUIRED)
            kind = "SINGLE_EXECUTION" if action == "submit-single-contract" else "CONTINUOUS"
            if request["contract"]["kind"] != kind:
                raise ValueError(f"{action} requires a {kind} contract")
        if action == "preflight":
            activation = capital_contract(request, native_mode)
            request = {"action": "PREFLIGHT", "command": {**activation, "action": "ACTIVATE_CONTRACT"}}
        else:
            request = {**request, "action": CAPITAL_ACTIONS[action]}
    with TemporaryDirectory(prefix=".capital-", dir=scratch_root) as folder:
        path = Path(folder) / "request.json"
        write(path, request)
        reply = native("myrmeon-control", *endpoint, "--request", str(path))
    if activation is not None and reply.get("status") == "PREFLIGHTED":
        reply["activation_arguments"] = activation
    return reply


def live_review_text(summary, worker, zh=False):
    lane = summary["lane"]
    def tr(cn, en):
        return cn if zh else en

    def label(value):
        # Keep untrusted market labels on one line, without directional controls.
        import unicodedata
        value = str(value)
        if len(value) > 180 or any(unicodedata.category(c)[0] == "C" or c in "\u2028\u2029" for c in value):
            raise ValueError("Unsafe or oversized Live review field")
        return value

    quote = label(lane["quote"])
    lines = [tr("真实资金交易", "REAL MONEY"),
             f'{label(lane["account_id"])} · {label(lane["endpoint"])} · {label(lane["instrument"])}',
             f'{tr("资金上限", "Capital cap")} {label(lane["capital_cap"])} {quote}  /  '
             f'{tr("单笔上限", "Order cap")} {label(lane["max_order_notional"])} {quote}']
    if worker is None and lane["funding_source"] == "desk-tickets":
        lines.append(tr("启用交易账户，不提交订单。","Activate the account without submitting orders."))
    elif worker is None and lane["funding_source"] == "UNALLOCATED":
        lines.append(tr("仅绑定资金管理服务，未授予本金。", "Service binding only. No capital grant."))
    else:
        grant, = lane["strategy_grants"]
        if grant.get("single_execution_id") is not None:
            raise ValueError(REINITIALIZE_REQUIRED)
        lines.append(f'{tr("持续策略", "Continuous")} · '
                     f'{label(grant["strategy_id"])} / {label(grant["strategy_version"])}')
        expiry = grant.get("expires_at_ns")
        until = datetime.fromtimestamp(expiry // 10**9, timezone.utc).astimezone().isoformat() if expiry else tr("未指定", "unspecified")
        lines.append(f'{tr("允许新增委托至", "New orders until")} {until}')
        lines.append(tr("到期不会自动撤单或平仓。", "Expiry does not cancel orders or close positions."))
    lines.append(f'SHA-256  {lane["lane_sha256"][:16]}…')
    return "\n".join(lines)


def local_live_confirm(text, zh):
    if os.name != "nt":
        raise ValueError("Use an explicit reviewed digest on this host")
    import ctypes
    title = "Myrmeon · 确认实盘授权" if zh else "Myrmeon · Live authorization"
    return ctypes.windll.user32.MessageBoxW(None, text, title, 0x134) == 6


def decimal_cash(text):
    from decimal import Decimal
    if not isinstance(text, str) or not re.fullmatch(r"(0|[1-9][0-9]{0,17})(\.[0-9]{1,8})?", text):
        raise ValueError("Use unsigned decimal strings with at most eight fractional digits")
    return Decimal(text)


def personal_shortfall(response, zh):
    if response.get("reason") != "INSUFFICIENT_FUNDS":
        return None
    quote = response.get("quote")
    if not isinstance(quote, str) or not re.fullmatch(r"[A-Za-z0-9._-]{1,32}", quote):
        return None
    try:
        need = decimal_cash(response.get("reserve"))
        free = decimal_cash(response.get("available"))
    except ValueError:
        return None
    if need <= free:
        return None
    gap = format(need - free, "f")
    if "." in gap:
        gap = gap.rstrip("0").rstrip(".")
    if zh:
        return f"订单未提交 · 资金不足。本单需预占 {need} {quote}，当前可用 {free} {quote}，还差 {gap} {quote}。"
    return f"Order not submitted · Insufficient funds. Required hold {need} {quote}, available {free} {quote}, short by {gap} {quote}."


def initial_readings(account):
    snapshot = native("myrmeon-control", "credentials", "read", account["account_id"])
    if (snapshot["account_id"] != account["account_id"] or snapshot["credential_revision"] != account["revision"]
            or snapshot["binding_comparison"] != "MATCH"
            or snapshot["local_live_sending_approval"] is not False):
        raise ValueError("Check the account identity and existing Live owner before onboarding")
    data = snapshot["readings"]
    return data


def initial_collateral(account):
    data = initial_readings(account)
    if any(data[key]["status"] != "OBSERVED" for key in ("private_authentication", "balances", "open_orders")):
        raise ValueError("Private account evidence incomplete")
    if data["open_orders"].get("coverage") != "COMPLETE_OPEN_ORDERS" or data["open_orders"]["data"] != []:
        raise ValueError("Reconcile open orders before opening a fresh lane")
    funds = data["balances"]["data"]
    if funds["decimals"] != 6 or not re.fullmatch(r"[0-9]{1,24}", funds["collateral_base_units"]):
        raise ValueError("Unknown collateral precision")
    whole, fraction = divmod(int(funds["collateral_base_units"]), 1_000_000)
    return f"{whole}.{fraction:06d}"


def binance_opening(account, perp):
    data = initial_readings(account)
    def observed(key):
        segment = data.get(key, {})
        if segment.get("status") != "OBSERVED":
            errors = segment.get("errors") or []
            if key == "balances" and errors:
                item = errors[0]
                raise ValueError(f"开账余额行不完整 / Incomplete balance row {item.get('row_index')} "
                                 f"{item.get('field')} {item.get('reason')}")
            raise ValueError(f"Binance {key} observation incomplete")
        return segment["data"]

    def amount(row, field):
        text = row.get(field)
        label = f"Binance {row['asset']} {field}={text!r}"
        if not isinstance(text, str) or not re.fullmatch(r"[0-9]+(?:[.][0-9]+)?", text):
            raise ValueError(f"{label} · 开账需要非负十进制金额 / Expected a nonnegative decimal")
        whole, _, fraction = text.partition(".")
        whole, fraction = whole.lstrip("0") or "0", fraction.rstrip("0")
        if len(fraction) > 8:
            raise ValueError(f"{label} · 开账最多支持 8 位小数，未舍入 / "
                             f"Cannot open with {len(fraction)} fractional digits. Maximum 8. No rounding applied")
        if len(whole) > 18:
            raise ValueError(f"{label} · 超过开账金额范围 / Opening amount exceeds 18 integer digits")
        return decimal_cash(whole + ("." + fraction if fraction else ""))

    if not observed("private_authentication") or not observed("identity"):
        raise ValueError("Missing Binance account evidence")
    if perp:
        if (observed("account_type") != "USD_M" or observed("margin_mode") != "SINGLE_ASSET"
                or observed("position_mode") != "ONE_WAY" or observed("positions") != []):
            raise ValueError("USD-M needs an empty one-way single-asset account for first activation")
    elif observed("account_type") != "SPOT" or observed("venue_can_trade") is not True:
        raise ValueError("Binance Spot account not available")
    balances = {}
    for index, row in enumerate(observed("balances")):
        asset = row.get("asset")
        if not isinstance(asset, str) or not re.fullmatch(r"[A-Za-z0-9_.-]{1,64}", asset):
            raise ValueError(f"开账资产标识不受支持 / Unsupported Binance asset {asset!r} at row {index}")
        if asset in balances:
            raise ValueError(f"开账资产重复 / Duplicate Binance asset {asset} at row {index}")
        free = amount(row, "balance" if perp else "free")
        if perp:
            if (amount(row, "availableBalance") != free or amount(row, "crossWalletBalance") != free
                    or not re.fullmatch(r"-?0+(?:[.]0+)?", row["crossUnPnl"])):
                raise ValueError(f"{asset} · Existing USD-M margin exposure requires reconciliation")
        elif amount(row, "locked") != 0:
            raise ValueError(f"{asset} · Existing Spot locks require reconciliation")
        balances[asset] = format(free,"f")
    return {k:v for k,v in balances.items() if decimal_cash(v)}


def validated_ticket_settings(intent):
    # Only explicit, reviewed owner settings can replace template defaults.
    options=intent.get("ticket_settings",{})
    keys={"min_order_notional","max_open_orders","price_band_bps","max_in_flight_notional"}
    if not isinstance(options,dict) or set(options)-keys:
        raise ValueError("Invalid ticket limits")
    for key,value in options.items():
        if key in ("max_open_orders","price_band_bps"):
            if type(value)!=int or not (0 if key=="price_band_bps" else 1) <= value <= (10000 if key=="price_band_bps" else 4096):
                raise ValueError(f"Invalid {key}")
        elif decimal_cash(value)<0 or (key!="min_order_notional" and not decimal_cash(value)):
            raise ValueError(f"Invalid {key}")
    return options


def ticket_settings(service,intent,*,reuse=False):
    options = validated_ticket_settings(intent)
    limits = service["limits"]
    limits.update(options)
    if decimal_cash(limits["min_order_notional"])>decimal_cash(intent["max_order"]):
        raise ValueError("Order cap below local minimum")
    if options and not reuse and not decimal_cash(intent["max_order"])<=decimal_cash(limits["max_in_flight_notional"])<=max(decimal_cash(intent["capital"]),decimal_cash(intent["max_order"])):
        raise ValueError("In-flight limit must cover one order and stay within the reviewed budget")


def check_ticket_value(order, minimum, limit, quote):
    from decimal import localcontext
    with localcontext() as ctx:
        ctx.prec = 60
        value = decimal_cash(order["price"]) * decimal_cash(order["quantity"])
        if value <= 0 or value < minimum:
            raise ValueError(f"订单金额低于本机最低金额 {minimum} {quote} / Below local minimum")
        if value > limit:
            raise ValueError("Order exceeds its cap")


def check_personal_payment_cap(intent):
    market = intent.get("execution") or {}
    order = intent.get("order") or {}
    if market.get("venue") == "binance" and order.get("order_type") == "MARKET":
        try:
            if 0 < decimal_cash(intent.get("max_order")) < decimal_cash(PERSONAL_UNBOUNDED):
                return
        except ValueError:
            pass
        if market.get("product") == "SPOT" and order.get("side") == "BUY":
            raise ValueError("请填写本单最高支付金额（不含手续费）。 / Enter a finite payment cap for this order, excluding fees.")
        raise ValueError("请填写本单上限。 / Enter a finite order cap for this market order.")


def _cash_terms(intent):
    if {"capital", "reinvest_bps", "opening_budget"} & intent.keys():
        raise ValueError("请移除旧版本金或收益设置。 / Remove legacy capital or profit settings. Manage funds in Funding.")


def _cash_strategy(intent):
    return intent["kind"] == "CONTINUOUS" and intent.get("execution", {}).get("product") != "PERP"


def _binance_market(intent, account, reuse):
    binding_spec = intent["execution"]
    product = binding_spec["product"]
    perp = product == "PERP"
    base, quote, symbol = (binding_spec[k] for k in ("base", "quote", "instrument"))
    if (binding_spec["venue"] != "binance" or product not in ("SPOT","PERP")
            or account["venue"] != "binance" or account["product"] != product
            or base == quote or symbol != base + quote
            or any(not re.fullmatch(r"[A-Z0-9]{1,20}", x) for x in (base, quote))):
        raise ValueError("Expected exact Binance product and base/quote symbol")
    limit, position = (decimal_cash(intent[k]) for k in ("max_order","max_position_notional"))
    fees = intent["fee_upper_bps"]
    if not (limit > 0 and (position > 0 or reuse and intent.get("inherit_account_limits") is True)
            and type(fees) is int and 0 <= fees <= 10000):
        raise ValueError("Require positive position and order limits and a fee ceiling")
    spec = document(PROGRAM / "config" / ("live-binance-usdm.lane.json" if perp else "live-binance-spot.lane.json"))
    service, reader = spec["service"], spec["reader"]
    if perp:
        initial, maintenance = (binding_spec[k] for k in ("initial_margin_bps","maintenance_margin_bps"))
        if type(initial) is not int or type(maintenance) is not int or not 0 < maintenance <= initial <= 10000:
            raise ValueError("Invalid explicit USD-M margin bounds")
        service["perp"] = dict(initial_margin_bps=initial,maintenance_margin_bps=maintenance)
    service.update(base=base, quote=quote, fee_bps=fees, risk_contract_version="myrmeon-risk/2")
    service["domain"].update(instrument=symbol,account=account["account_id"])
    service["venue"].update(credential_ref=account["account_id"],credential_revision=account["revision"])
    reader["instrument"] = service["market_sources"][0]["instrument"] = symbol
    service["limits"].update(max_order_notional=intent["max_order"],max_in_flight_notional=intent["max_order"],
                             max_position_notional=intent["max_position_notional"],
                             confirmed_position_basis="GROSS_PERP" if perp else "SPOT_REFERENCE")
    if intent["kind"] == "SINGLE_EXECUTION":
        check_personal_payment_cap(intent)
        order = intent["order"]
        market = order["order_type"] == "MARKET"
        fields = {"side","order_type","quantity"} if market else {"side","order_type","quantity","time_in_force","price"}
        if perp and "reduce_only" in order and type(order["reduce_only"]) is bool:
            fields.add("reduce_only")
        if (set(order) != fields or order["side"] not in ("BUY","SELL")
                or not market and (order["order_type"] != "LIMIT" or order["time_in_force"] not in ("GTC","IOC","FOK"))):
            raise ValueError("Expected MARKET (quantity only) or LIMIT (price, quantity and time_in_force)")
        qty = decimal_cash(order["quantity"])
        if qty <= 0:
            raise ValueError("Quantity must be positive")
        ticket_settings(service,intent,reuse=reuse)
        minimum = decimal_cash(service["limits"]["min_order_notional"])
        if limit < minimum:
            raise ValueError(f"Order cap below local minimum {minimum} {quote}")
        if not market:
            check_ticket_value(order, minimum, limit, quote)
    return spec


def _prediction_market(intent, account, reuse):
    template = PROGRAM / "config/live-polymarket.lane.json"
    spec = document(template)
    service = spec["service"]
    market = intent["market"]
    if market.get("closed") is True or market.get("active") is False:
        raise ValueError("Market closed or inactive")
    mapped, = native("myrmeon-reader", "--polymarket-claims", request=[market])
    choices = [row for row in mapped.get("outcomes", []) if row["asset_id"] == intent["asset_id"]]
    if mapped["mapping"] != "RESOLVED" or len(choices) != 1 or choices[0]["name"] != intent["outcome"]:
        raise ValueError("Resolve one exact market, token and outcome")
    choice = choices[0]
    instrument = choice["instrument"]
    limit = intent["max_order"]
    if decimal_cash(limit) <= 0:
        raise ValueError("Require positive order limit")
    service["limits"].update(max_order_notional=limit, max_in_flight_notional=limit)
    if intent["kind"]=="SINGLE_EXECUTION":
        ticket_settings(service,intent,reuse=reuse)
    minimum = service["limits"].get("min_order_notional", "0")
    if decimal_cash(limit) < decimal_cash(minimum):
        raise ValueError(f"单笔上限 {limit} pUSD 低于本机最低订单金额 {minimum} pUSD，未提交。 / Order cap below local minimum.")
    tick, fees = decimal_cash(intent["tick_size"]), intent["fee_upper_bps"]
    if not 0 < tick < 1 or type(fees) is not int or not 0 <= fees <= 10_000:
        raise ValueError("Explicit tick size and verified fee ceiling required")
    if fees == 0 and market.get("feesEnabled") is not False:
        raise ValueError("Zero fee ceiling needs explicit fee-free evidence")
    service["domain"].update(instrument=instrument, account=account["account_id"])
    service["venue"].update(credential_ref=account["account_id"], credential_revision=account["revision"],
                            claims=[{key: intent[key] for key in ("market", "asset_id", "tick_size", "fee_upper_bps")}])
    service["fee_bps"] = fees
    service["base"] = instrument
    service["market_sources"][0]["instrument"] = instrument
    spec["reader"].update(instrument=instrument, polymarket_market=market)
    if intent["kind"] == "SINGLE_EXECUTION":
        order = intent["order"]
        side, tif = order["side"], order["order_type"]
        budget = side == "BUY" and tif in ("FAK","FOK")
        size = "total_pusd" if budget else "quantity"
        if (set(order) != {"side","order_type","price",size} or side not in ("BUY","SELL")
                or tif not in ("FAK","FOK","GTC") or not 0 < decimal_cash(order["price"]) < 1
                or decimal_cash(order["price"]) % tick):
            raise ValueError("Expected tick-aligned price and pUSD budget for immediate buys, shares otherwise")
        if budget:
            total = decimal_cash(order[size])
            units = total * 1000000
            if total > decimal_cash(limit) or units != int(units):
                raise ValueError("Budget exceeds cap or is not in whole micro-pUSD")
            # Same integer funding rule as PredictionBudget::fund.
            principal = int(units) * 10000 // (10000 + fees)
            if principal <= 0 or principal < decimal_cash(minimum)*1000000:
                raise ValueError(f"预留费用后本金低于本机最低金额 {minimum} pUSD，未提交。 / Funded principal below local minimum.")
        else:
            check_ticket_value(order,decimal_cash(minimum),decimal_cash(limit),"pUSD")
    return spec


def _market_book(intent, account, owner, reuse):
    cash = _cash_strategy(intent)
    if cash and (reuse or owner == "desk-tickets"):
        _cash_terms(intent)
        budget = None
    else:
        if cash and ("capital" in intent or "reinvest_bps" in intent):
            raise ValueError("Legacy cash contract. Review an explicit sealed opening budget.")
        budget = intent.get("opening_budget" if cash else "capital")
        sale = (intent["kind"] == "SINGLE_EXECUTION" and intent.get("execution", {}).get("product") == "SPOT"
                and intent["order"].get("side") == "SELL")
        if decimal_cash(budget) <= 0 or (not sale and decimal_cash(intent["max_order"]) > decimal_cash(budget)):
            raise ValueError("Require a positive budget covering the order limit")
    market = _binance_market if "execution" in intent else _prediction_market
    spec = market(intent, account, reuse)
    if budget is not None:
        spec["service"]["capital"]["cap"] = budget
    if reuse:
        return spec
    execution = intent.get("execution")
    service = spec["service"]
    base, quote = service["base"], service["quote"]
    perp = service["domain"]["product"] == "PERP"
    balances = binance_opening(account, perp) if execution else {quote: initial_collateral(account)}
    service["balances"] = balances if perp else {base: "0", **balances}
    service["allocations"] = [dict(strategy=owner, asset=quote, amount=budget or balances.get(quote,"0"))]
    if execution and "inventory" in execution:
        inv = execution["inventory"]
        if (perp or set(inv) != {"qty", "cost"} or not 0 < decimal_cash(inv["qty"]) <= decimal_cash(balances.get(base,"0"))
                or decimal_cash(inv["cost"]) <= 0):
            raise ValueError("Expected available Spot inventory and verified cost basis")
        service["inventory"] = [dict(strategy=owner, asset=base, **inv)]
    if (execution and not perp and intent["kind"] == "SINGLE_EXECUTION" and intent["order"]["side"] == "SELL"
            and decimal_cash(execution.get("inventory", {}).get("qty", "0")) < decimal_cash(intent["order"]["quantity"])):
        raise ValueError("Sell exceeds assigned Spot inventory")
    return spec


def _manual_market(intent, account, *, reuse=False):
    spec = _market_book(intent, account, "desk-tickets", reuse)
    spec.pop("worker_request", None)
    spec.pop("live_grant", None)
    if not reuse:
        personal_wallet(spec["service"], intent=intent)
    return spec


def connection_plan(intent, account, expires, reuse=False):
    """Only a continuous strategy can attach a Worker. Orders use the account's native request."""
    if intent["kind"] == "SINGLE_EXECUTION":
        return _manual_market(intent, account, reuse=reuse), None
    if intent["kind"] != "CONTINUOUS":
        raise ValueError("Unknown contract kind")
    mode = "LIVE_CONTROLLED" if reuse and account.get("environment") == "LIVE_CONTROLLED" else "LIVE"
    request, _ = validated_live_request(intent["strategy"], mode, operator=True)
    spec = _market_book(intent, account, request["manifest"]["strategy_id"], reuse)
    service = spec["service"]
    if not reuse and decimal_cash(service["balances"].get(service["quote"], "0")) < decimal_cash(service["capital"]["cap"]):
        raise ValueError("Insufficient observed quote balance" if "execution" in intent else "Capital exceeds observed collateral")
    spec["live_grant"]["expires_at_ns"] = expires
    service["limits"]["max_open_orders"] = 1
    return spec, request


def manual_settings(spec, request, policy):
    """Bind private operations to this exact static grant. No MCP or legacy lane opts in."""
    reference = "operator-" + uuid4().hex
    spec["principal"] = "private-operator"
    spec["live_grant"]["authorization_ref"] = reference
    risk = spec["service"].setdefault("execution_risk", {})
    risk["manual_operator"] = reference
    if spec["service"].get("domain",{}).get("product") in ("SPOT","PREDICTION_CLAIM"):
        risk["account_watch"] = True
    if policy is None:
        return
    if (not isinstance(policy, dict) or set(policy)-{"cancel_opening","handoff_protection"} != {"max_attempts", "interval_ms", "timeout_ms"}
            or any(type(policy.get(key,False)) is not bool for key in ("cancel_opening","handoff_protection"))):
        raise ValueError("Wind-down requires max_attempts, interval_ms and timeout_ms")
    for field, upper in (("max_attempts", 10000), ("interval_ms", 86400000), ("timeout_ms", 86400000)):
        if type(policy[field]) is not int or not 1 <= policy[field] <= upper:
            raise ValueError(f"Invalid wind-down {field}")
    if policy["timeout_ms"] < policy["interval_ms"]:
        raise ValueError("Wind-down timeout is shorter than the retry interval")

    def uses_exit(node):
        if node.get("kind") in ("AND", "OR"):
            return any(map(uses_exit, node["items"]))
        flag = dict(kind="ECONOMIC", field="EXIT_REQUESTED")
        return node in (compare(flag, "EQ", "1"), compare(flag, "GT", "0"))

    perp = spec["service"].get("domain",{}).get("product") == "PERP"
    if not any(rule["action"].get("kind") == "PLACE_NATIVE"
               and (rule["action"].get("reduce_only") is True if perp else
                    rule["action"].get("side") == "SELL" and not rule["action"].get("reduce_only"))
               and uses_exit(rule["when"]) for rule in request["program"]["rules"]):
        raise ValueError("Wind-down requires an approved reduction rule testing EXIT_REQUESTED == 1 or > 0")
    risk.update(account_watch=True, manual_exit=policy)


def account_readers(cfg):
    return sorted(k for k in cfg.get("components", {}) if re.fullmatch(r"reader_route[1-9][0-9]?", k))


def connection_id(lane, intent, start):
    fingerprint = sha256(json.dumps(["live-connect/1", intent, start], sort_keys=True, allow_nan=False).encode())
    for name in ("service", "worker", "reader", "journal", "control", "supervisor"):
        fingerprint.update(sha256((lane / f"{name}.json").read_bytes()).digest())
    for name in account_readers(document(lane/"supervisor.json")):
        fingerprint.update(sha256((lane / f"{name}.json").read_bytes()).digest())
    return fingerprint.hexdigest()


# Largest amount expressible by the public cash grammar. Zero denies all orders.
PERSONAL_OPEN_UNBOUNDED = 9007199254740991  # largest portable exact JSON integer
PERSONAL_UNBOUNDED = "999999999999999999.99999999"


def personal_wallet(service, *, intent=None):
    allocation, = service["allocations"]
    if allocation["strategy"] != "desk-tickets":
        raise ValueError("Expected a personal account allocation")
    intent = intent or {}
    explicit = validated_ticket_settings(intent)
    opening = service["balances"].get(allocation["asset"],"0")
    limits = service["limits"]
    limits.update(max_open_orders=explicit.get("max_open_orders", PERSONAL_OPEN_UNBOUNDED),
                  max_order_notional=PERSONAL_UNBOUNDED,
                  max_in_flight_notional=explicit.get("max_in_flight_notional",PERSONAL_UNBOUNDED),
                  price_band_bps=explicit.get("price_band_bps"))
    cap = PERSONAL_UNBOUNDED
    sources = {key:("EXPLICIT" if key in explicit or key in intent else "DEFAULT") for key in limits}
    sources["capital.cap"]="DEFAULT"
    allocation["amount"]=min((opening,cap),key=decimal_cash)
    service["capital"]["cap"]=cap
    service["account_policy"]=dict(schema="personal-policy/1", sources=sources, wallet_scope="PERSONAL")


def account_limit_evidence(service):
    """Preserve native values. Only a documented field/default pair denotes a placeholder."""
    limits = service.get("limits") or {}
    policy = service.get("account_policy")
    sources = policy.get("sources") if isinstance(policy, dict) and policy.get("schema") == "personal-policy/1" else None
    placeholders = {"capital.cap": PERSONAL_UNBOUNDED, "max_order_notional": PERSONAL_UNBOUNDED,
                    "max_in_flight_notional": PERSONAL_UNBOUNDED, "max_open_orders": PERSONAL_OPEN_UNBOUNDED}
    result = {}
    for key in (*placeholders, "min_order_notional", "price_band_bps",
                "max_position_notional", "max_account_position_notional"):
        source = sources.get(key) if isinstance(sources, dict) else None
        if source not in ("EXPLICIT", "DEFAULT"):
            source = "UNKNOWN"
        value = (service.get("capital") or {}).get("cap") if key == "capital.cap" else limits.get(key)
        state = "UNKNOWN"
        if key == "max_open_orders":
            if type(value) is int and 0 <= value < 2**63:
                state = "FINITE"
        elif key == "price_band_bps":
            if type(value) is int and 0 <= value <= 10000:
                state = "FINITE"
            elif key in limits and value is None and source != "UNKNOWN":
                state = "DISABLED"
        else:
            try:
                amount = decimal_cash(value)
            except ValueError:
                pass
            else:
                state = "FINITE"
                if key in ("max_position_notional", "max_account_position_notional") and amount == 0:
                    state = "DISABLED" if source != "UNKNOWN" else "UNKNOWN"
        if state == "FINITE" and source == "DEFAULT" and placeholders.get(key) == value:
            state = "DISABLED"
        if type(value) is int and abs(value) > PERSONAL_OPEN_UNBOUNDED:
            value = str(value)
        if not isinstance(value, str) and type(value) is not int:
            value = None
        result[key] = dict(source=source, state=state, value=value)
    return result


def _limit_label(row, zh):
    value = row["value"]
    if row["state"] == "DISABLED":
        value = "未另设限额" if zh else "No additional limit"
    elif row["state"] == "UNKNOWN":
        value = ("未知" if zh else "Unknown") + (f" ({value})" if value is not None else "")
    return f'{value} [{row["source"]}]'


def wallet_summary(service, keys, zh):
    evidence = account_limit_evidence(service)
    display = {k: service.get(k) for k in keys}
    for section in ("limits", "capital"):
        if isinstance(display.get(section), dict):
            rows = display[section] = display[section].copy()
            for key in rows:
                row = evidence.get("capital." + key if section == "capital" else key)
                if row:
                    rows[key] = _limit_label(row, zh)
    return json.dumps(display, ensure_ascii=False)


def manual_authority(service):
    operator = (service.get("execution_risk") or {}).get("manual_operator")
    domain = service.get("domain", {})
    return (operator == "private-operator" and service.get("execution_authorizations", []) == []
            and (domain.get("venue"), domain.get("product")) in
                (("binance", "SPOT"), ("binance", "PERP"), ("polymarket", "PREDICTION_CLAIM"))
            and (service.get("account_policy") or {}).get("schema") == "personal-policy/1")


def static_operator_grant(svc):
    grants = svc.get("execution_authorizations")
    if not isinstance(grants, list) or len(grants) != 1 or not isinstance(grants[0], dict):
        raise ValueError("Expected exactly one original execution grant")
    grant, = grants
    if not all(isinstance(grant.get(k), str) and grant[k] for k in ("authorization_ref", "strategy_id")):
        raise ValueError("Incomplete original execution grant")
    if "single_execution" in grant or grant["strategy_id"] == "desk-tickets":
        raise ValueError(REINITIALIZE_REQUIRED)
    risk = svc.get("execution_risk")
    if (not isinstance(risk, dict) or risk.get("manual_operator") != grant["authorization_ref"]
            or not grant["authorization_ref"].startswith("operator-")):
        raise ValueError("Original operator binding changed")
    return grant


def personal_margin_policy(domain):
    domain.update(margin_policy="FIXED_USDM_BOOKS_V1",perp_execution_policies=[dict(
        strategy="desk-tickets",instrument=domain["instrument"],authority_ref="personal-market-v1",
        opening_risk="VISIBLE_BOOK_ESTIMATE",close_position_sides=[])])
    domain.setdefault("spot_instruments",[])


def margin_review(svc,zh):
    pairs={svc["domain"]["instrument"]:svc["allocations"][0]["strategy"]}
    pairs.update({r["instrument"]:r["strategies"][0] for r in svc["domain"]["spot_instruments"]})
    warning = ""
    if svc["domain"].get("perp_execution_policies"):
        warning = ("\n主标的市价开仓按可见深度估算风险，成交价和实际金额可能超出估计。每笔仍须确认。" if zh else
                   "\nPrimary market entries use visible depth for risk estimates. Actual cost can exceed estimates. Each ticket requires confirmation.")
    return warning + ("\n单向全仓：整个 USD-M 钱包承担保证金责任，策略额度不能隔离亏损。固定归属 " if zh else
            "\nOne-way cross margin. The whole USD-M wallet is liable. Strategy limits do not isolate losses. Fixed owners ") + json.dumps(pairs,sort_keys=True)


def prepare_desk_routes(spec, intent):
    rows=intent["additional_markets"]
    svc=spec["service"]
    domain=svc["domain"]
    if (not isinstance(rows,list) or not 1<=len(rows)<=(31 if domain["product"]=="PREDICTION_CLAIM" else 63)
            or domain["product"] not in ("SPOT","PREDICTION_CLAIM","PERP")):
        raise ValueError("Expected supported additional account markets")
    domain["spot_instruments"]=[]
    perp=domain["product"]=="PERP"
    if perp:
        domain["margin_policy"]="FIXED_USDM_BOOKS_V1"
        svc["execution_risk"]["account_watch"]=True
    assigned={s["strategy"] for s in svc["allocations"]}
    primary_fee=svc["fee_bps"]
    for row in rows:
        members=[]
        if not isinstance(row,dict):
            raise ValueError("Invalid account market")
        if domain["product"] in ("SPOT","PERP"):
            expected={"base","quote","instrument"}
            if perp:
                expected.add("strategy_id")
            if set(row)!=expected or row["quote"]!=svc["quote"]:
                raise ValueError("Additional markets require the same quote and a fixed strategy ID for USD-M")
            base,symbol=row["base"],row["instrument"]
            if not isinstance(base,str) or not re.fullmatch("[A-Z0-9]{1,20}",base) or symbol!=base+svc["quote"]:
                raise ValueError("Invalid market binding")
            if perp:
                owner=row["strategy_id"]
                if (not isinstance(owner, str) or not re.fullmatch("[a-zA-Z0-9_-]{1,64}", owner)
                        or owner == "desk-tickets" or owner in assigned):
                    raise ValueError("Each perpetual instrument requires its own fixed strategy")
                assigned.add(owner)
                members=[owner]
        else:
            if set(row)-{"fee_upper_bps"}!={"market","asset_id","outcome","tick_size"}:
                raise ValueError("Provide an exact outcome binding")
            market=row["market"]
            if not isinstance(market,dict) or market.get("closed") or market.get("active") is False:
                raise ValueError("Inactive outcome market")
            mapped,=native("myrmeon-reader","--polymarket-claims",request=[market])
            choices=[item for item in mapped.get("outcomes",[]) if item["asset_id"]==row["asset_id"] and item["name"]==row["outcome"]]
            fee=row.get("fee_upper_bps",primary_fee)
            if type(fee)!=int or not 0<=fee<=10000:
                raise ValueError("Invalid outcome fee ceiling")
            if (mapped["mapping"]!="RESOLVED" or len(choices)!=1 or not 0<decimal_cash(row["tick_size"])<1
                    or (not fee and market.get("feesEnabled") is not False)):
                raise ValueError("Cannot verify outcome, tick or fee scope")
            base=symbol=choices[0]["instrument"]
            svc["venue"]["claims"].append(dict(market=market,asset_id=row["asset_id"],tick_size=row["tick_size"],fee_upper_bps=fee))
            svc["fee_bps"]=max(svc["fee_bps"],fee)
        domain["spot_instruments"].append(dict(instrument=symbol,base=base,quote=svc["quote"],strategies=members))
        if not perp:
            svc["balances"].setdefault(base,"0")
        svc["market_sources"].append(dict(svc["market_sources"][0],instrument=symbol))
    desk_routes(svc)


def fee_scope_summary(service,zh):
    rows=service["venue"].get("claims",[])
    if len(rows)<2:
        return ""
    return ("\n各代币费率上限 (bps) " if zh else "\nAsset fee ceilings (bps) ")+json.dumps(
        {r["asset_id"]:r["fee_upper_bps"] for r in rows},sort_keys=True)+(
        " · 统一保守预留 " if zh else " · conservative reserve ")+str(service["fee_bps"])+" bps"


def desk_routes(svc):
    """Static routes in the original account grant, excluding ticket-specific registrations."""
    domain = svc['domain']
    routes = {domain['instrument']: svc['base']}
    for row in domain.get('spot_instruments', []):
        if (domain['product'] not in ('SPOT','PREDICTION_CLAIM','PERP')
                or row['quote'] != svc['quote'] or row['instrument'] in routes
                or row['base'] in routes.values() or row['base']==svc['quote']):
            raise ValueError('Ambiguous or incompatible settlement route')
        routes[row['instrument']] = row['base']
    if len(routes)>64:
        raise ValueError('Too many instruments for one reviewed grant')
    return routes


def claim_market(claim):
    # Exclude changing labels and public quotes from the original market identity.
    market = claim["market"]
    return {k:market[k] for k in ("id", "version", "conditionId", "outcomes", "negRisk",
            "clobTokenIds" if market["version"] == "v1" else "positionIds") if k in market}


def _desk_digest(value):
    # Match Digest::of_json on native service documents (including UTF-8 paths).
    return sha256(json.dumps(value, ensure_ascii=False, allow_nan=False, sort_keys=True,
                             separators=(",", ":")).encode("utf-8")).hexdigest()


def _desk_id(value):
    if not isinstance(value, str) or not re.fullmatch(r"[A-Za-z0-9._:/-]{1,128}", value):
        raise ValueError("Invalid desk authorization identifier")
    return value


def _desk_label(value):
    # Capital identifiers (unlike native strategy IDs) may use UTF-8 task names.
    if (not isinstance(value, str) or not value or len(value.encode("utf-8")) > 128
            or value.strip() != value or not value.isprintable()):
        raise ValueError("Invalid grant, task or command identifier")
    return value


def _desk_set(rows):
    if not isinstance(rows, list) or not rows:
        raise ValueError("An explicit nonempty authorization scope is required")
    ids = sorted(_desk_id(value) for value in rows)
    if len(set(ids)) != len(ids):
        raise ValueError("Duplicate desk authorization identifier")
    return ids


def _desk_source(svc):
    require_current_service(svc)
    domain, venue, risk = svc["domain"], svc["venue"], svc["execution_risk"]
    account, quote = _desk_id(domain["account"]), _desk_id(svc["quote"])
    prediction = (domain["venue"], domain["product"]) == ("polymarket", "PREDICTION_CLAIM")
    if prediction:
        if quote != "pUSD" or svc["capital"].get("policy") != "FIXED_CAPITAL" or svc.get("inventory"):
            raise ValueError("Expected an original pUSD personal settlement book")
    elif (domain["venue"], domain["product"]) != ("binance", "SPOT"):
        raise ValueError("Unsupported desk venue or product")
    adapter = "POLYMARKET_NATIVE" if prediction else "BINANCE_NATIVE"
    specific = {"claims", "polygon_rpc_url", "reconciliation_poll_ms"} if prediction else {"recv_window_ms"}
    if svc["mode"] == "LIVE_CONTROLLED":
        if venue["adapter"] != adapter + "_LOOPBACK":
            raise ValueError("Expected a native loopback desk")
        local_addr(venue["addr"])
        if "capital_fixture_authority_dir" not in svc:
            if "fixture_credentials" in venue or "polygon_rpc_url" in venue:
                raise ValueError("Expected registered controlled credentials and local endpoints")
            if prediction:
                local_addr(venue["polygon_rpc_addr"])
    elif (svc["mode"] != "LIVE" or venue["adapter"] != adapter + "_LIVE"
          or "capital_fixture_authority_dir" in svc
          or venue.keys() - {"adapter", "credential_ref", "credential_revision", "timeout_ms"} - specific):
        raise ValueError("Expected the original native personal desk")
    if (venue["credential_ref"] != account or type(venue["credential_revision"]) is not int
            or not 0 < venue["credential_revision"] < 2**63 or svc["execution_authorizations"] != []
            or not manual_authority(svc) or risk["account_watch"] is not True
            or "manual_exit" in risk or not svc.get("recovery")
            or any(row.get("spot_fees", {"basis":"QUOTE"})["basis"] != "QUOTE" for row in (domain, svc))):
        raise ValueError("Expected the approved Manual book with settlement currency fees")
    book, = svc["allocations"]
    if book["strategy"] != "desk-tickets" or book["asset"] != quote:
        raise ValueError("Expected the original personal settlement book")
    return dict(schema="myrmeon-desk-principal/1", book="desk-tickets", rule="REVOLVING",
                venue=domain["venue"], product=domain["product"], mode=svc["mode"], account=account, settlement_asset=quote)


def _desk_binding(svc, status):
    """Only the private native owner can attest the approved Live credential and opening."""
    if svc["mode"] == "LIVE_CONTROLLED" and "desk_binding" not in status:
        if svc.get("capital_fixture_authority_dir") and "controlled_desk_binding" not in status:
            return _desk_digest(svc)
        binding = status.get("controlled_desk_binding")
        if (status.get("type") != "CAPITAL_RESULT" or "capital_fixture_authority_dir" in svc
                or not isinstance(binding, str) or not re.fullmatch(r"[0-9a-f]{64}", binding)
                or binding in ("0" * 64, _desk_digest(svc))
                or status.get("controlled_service_sha256") != _desk_digest(svc)):
            raise ValueError("Missing verified controlled desk binding")
        return binding
    binding = status.get("desk_binding")
    if (svc["mode"] != "LIVE" or status.get("type") != "CAPITAL_RESULT"
            or not isinstance(binding, str) or not re.fullmatch(r"[0-9a-f]{64}", binding)
            or binding in ("0" * 64, _desk_digest(svc))):
        raise ValueError("Missing independent native desk binding")
    return binding


def _desk_off(value):
    """Only the explicit tagged form disables a Grant limit."""
    return type(value) is dict and value == {"mode": "OFF"}


def _desk_current(grant, now_ms):
    deadline = grant["expires_at_ms"]
    return (grant.get("revoked") is False and type(now_ms) is int and 0 <= now_ms < 2**63
            and (_desk_off(deadline) or type(deadline) is int and now_ms < deadline < 2**63))


def _desk_limit_scope(source):
    return (source.get("mode") == "LIVE_CONTROLLED" and source.get("product") == "SPOT"
            and source.get("venue") == "binance" and source.get("book") == "desk-tickets"
            and source.get("schema") == "myrmeon-desk-principal/1")


def _desk_first_terms(terms, source):
    if set(terms) != {"grant_id", "principal_limit", "instruments", "tasks"}:
        raise ValueError("Specify only the initial grant, limits, instruments and task terms")
    limits, owners, rotation = {}, {}, []
    for task, rule in terms["tasks"].items():
        if type(rule["allow_rotation"]) is not bool:
            raise ValueError("Explicit task rotation permission required")
        if rule["allow_rotation"]:
            rotation.append(task)
        owners[task] = _desk_set(rule["strategies"])
        limits[task] = {key: value for key, value in rule.items() if key not in ("allow_rotation", "strategies")}
        if len(terms["tasks"]) == 1 and not _desk_off(terms["principal_limit"]):
            limits[task].setdefault("max_principal", terms["principal_limit"])
    return dict(grant_id=terms["grant_id"], grant_generation=1, principal_limit=terms["principal_limit"],
                instruments=_desk_set(terms["instruments"]),
                task_limits=limits, principal_source=dict(source, strategies_by_task=owners, rotation_tasks=sorted(rotation)))


def _desk_check_terms(svc, source, request):
    _desk_label(request["grant_id"])
    account = decimal_cash(svc["capital"]["cap"])
    off = _desk_off(request["principal_limit"])
    if (off or _desk_off(request.get("expires_at_ms"))) and not _desk_limit_scope(source):
        raise ValueError("Independent limits require a controlled Spot desk")
    # The account ceiling still bounds every Task when the Grant total is disabled.
    limit = account if off else decimal_cash(request["principal_limit"])
    if not 0 < limit <= account or limit >= decimal_cash(PERSONAL_UNBOUNDED):
        raise ValueError("Invalid grant ceiling")
    routes = _desk_set(request["instruments"])
    extra = set(routes).difference(desk_routes(svc))
    if routes != request["instruments"] or extra and not (
            svc["domain"]["product"] == "PREDICTION_CLAIM" and svc["mode"] == "LIVE"
            and all(re.fullmatch(r"pm[.][0-9a-f]{64}", route) for route in extra)):
        raise ValueError("Grant instruments outside the reviewed account")
    scope = request["principal_source"]
    tasks, owners, rotation = request["task_limits"], scope["strategies_by_task"], scope["rotation_tasks"]
    if (not tasks or set(owners) != set(tasks) or rotation != sorted(set(rotation))
            or not set(rotation).issubset(tasks)
            or scope != dict(source, strategies_by_task=owners, rotation_tasks=rotation)):
        raise ValueError("Original desk source or task scope changed")
    seen = {"desk-tickets"}
    for task, rule in tasks.items():
        ids = _desk_set(owners[_desk_label(task)])
        if ids != owners[task] or seen.intersection(ids):
            raise ValueError("Each strategy must belong to exactly one task")
        seen.update(ids)
        if (set(rule) - {"max_principal", "allow_additional_principal", "max_cumulative_notional"}
                or type(rule["allow_additional_principal"]) is not bool
                or not 0 < decimal_cash(rule["max_principal"]) <= limit):
            raise ValueError("Invalid task principal or additional funding terms")
        if "max_cumulative_notional" in rule:
            # An explicit zero turnover limit disallows trading. Never drop it on renewal.
            if decimal_cash(rule["max_cumulative_notional"]) >= decimal_cash(PERSONAL_UNBOUNDED):
                raise ValueError("Invalid task turnover limit")


def _confirmed_desk_grant(status, binding, *, exit_at_ms=None):
    if (status.get("type", "CAPITAL_RESULT") != "CAPITAL_RESULT" or status["status"] != "OK"
            or status["capital"]["projection"] != "DURABLE"):
        raise ValueError("Confirmed native capital status required")
    grant = status["capital"]["grant"]
    if (set(grant) != {"principal","credential_binding","revoked","expires_at_ms","grant_id",
                       "grant_generation","principal_limit","instruments",
                       "task_limits","principal_source"}
            or type(grant["revoked"]) is not bool or grant["principal"] != "private-operator"
            or grant["credential_binding"] != binding
            or not (_desk_off(grant["expires_at_ms"]) or type(grant["expires_at_ms"]) is int
                    and 0 < grant["expires_at_ms"] < 2**63)
            or type(grant["grant_generation"]) is not int
            or not 0 < grant["grant_generation"] < 2**63):
        raise ValueError("Expected the original confirmed desk grant")
    off = _desk_off(grant["principal_limit"])
    untimed = _desk_off(grant["expires_at_ms"])
    if ((off or untimed) and not _desk_limit_scope(grant["principal_source"])
            or off != _desk_off(status["capital"].get("remaining_principal"))
            or untimed and status["capital"].get("grant_expired") is not False):
        raise ValueError("Inconsistent Grant limit evidence")
    if exit_at_ms is None:
        if grant["revoked"]:
            raise ValueError("Revoked desk grant")
    elif not grant["revoked"] and status["capital"].get("grant_expired") is not True and (untimed or grant["expires_at_ms"] > exit_at_ms):
        raise ValueError("A one-time exit requires an expired or revoked grant")
    return grant


def desk_authorization_plan(svc, status, *, command_id, expires_at_ms, now_ms, terms=None, limit=None, task_limits=None, takeover=None):
    """Build one review, without dispatch or allocation. Native control injects principal and binding."""
    from copy import deepcopy
    untimed = _desk_off(expires_at_ms)
    if (type(now_ms) is not int or not 0 <= now_ms < 2**63
            or not untimed and not (type(expires_at_ms) is int and now_ms < expires_at_ms < 2**63)):
        raise ValueError("An explicit future authorization expiry in milliseconds is required")
    try:
        if status.get("type", "CAPITAL_RESULT") != "CAPITAL_RESULT":
            raise ValueError("Expected native capital status")
        source = _desk_source(svc)
        binding = _desk_binding(svc, status)
        if untimed and (terms is None or not _desk_limit_scope(source)):
            raise ValueError("A disabled deadline requires a separate controlled opening")
        if terms is not None:
            if limit is not None or task_limits is not None:
                raise ValueError("Specify opening limits once in grant terms")
            fields = {"type", "status"}
            if svc["mode"] == "LIVE" or "controlled_desk_binding" in status:
                if svc["mode"] == "LIVE":
                    fields.update(("desk_binding", "source_balance"))
                else:
                    fields.update(("controlled_desk_binding", "controlled_service_sha256", "source_balance"))
                balance = status["source_balance"]
                if (balance["funding_evidence_ready"] is not True or balance["exit_evidence_ready"] is not False
                        or balance["book"] != source["book"] or balance["asset"] != source["settlement_asset"]
                        or type(balance["financial_revision"]) is not int
                        or not 0 <= balance["financial_revision"] < 2**63):
                    raise ValueError("Unverified native Live desk opening")
            if status.get("status") != "UNBOUND" or set(status) - fields:
                raise ValueError("An initial authorization requires an unbound account")
            operation = "AUTHORIZE"
            request = _desk_first_terms(terms, source)
        else:
            request = deepcopy(_confirmed_desk_grant(status, binding))
            _desk_check_terms(svc, source, request)
            if request["grant_generation"] == 2**63 - 1:
                raise ValueError("No further authorization generation available")
            operation = "RENEW"
            capital = status["capital"]
            off = _desk_off(request["principal_limit"])
            if (_desk_off(request["expires_at_ms"]) or off and (
                    limit is not None or task_limits is not None or takeover or capital["grant_expired"]
                    or not now_ms < request["expires_at_ms"] <= expires_at_ms)):
                raise ValueError("A switched Grant only permits an unchanged finite-term extension")
            current = None if off else decimal_cash(request["principal_limit"])
            updated = decimal_cash(limit) if limit is not None else current
            tasks = request["task_limits"]
            if task_limits is not None and (not isinstance(task_limits, dict) or set(task_limits) != set(tasks)):
                raise ValueError("Review the limits of all original tasks")
            if not off and updated < decimal_cash(capital["allocated_principal"]):
                raise ValueError("Budget must cover committed principal including losses")
            if not off:
                request["principal_limit"] = format(updated.normalize(), "f")
            for task, rule in tasks.items():
                old = decimal_cash(rule["max_principal"])
                value = (decimal_cash(task_limits[task]) if task_limits is not None else
                         updated if len(tasks) == 1 and old == current else old)
                if value < decimal_cash(capital["task_committed"].get(task, "0")):
                    raise ValueError("Task budget must cover its committed principal")
                rule["max_principal"] = format(value.normalize(), "f")
            if type(capital.get("grant_expired")) is not bool or (
                    capital["grant_expired"] and expires_at_ms <= request["expires_at_ms"]):
                raise ValueError("A confirmed expired grant needs a later deadline")
            for key in ("principal", "credential_binding", "revoked"):
                del request[key]
            request["grant_generation"] += 1
            if takeover:
                task, strategy = takeover
                if not capital["grant_expired"]:
                    raise ValueError("Only an expired grant can add a new position manager")
                groups = request["principal_source"]["strategies_by_task"]
                groups[task] = _desk_set([*groups[task], strategy])
        _desk_check_terms(svc, source, request)
        request.update(action="AUTHORIZE", command_id=_desk_label(command_id), expires_at_ms=expires_at_ms)
        plan = dict(operation=operation, principal="private-operator", service_sha256=_desk_digest(svc),
                    credential_revision=svc["venue"]["credential_revision"], request=request)
        if svc["mode"] == "LIVE" or "controlled_desk_binding" in status:
            plan["desk_binding"] = binding
        return dict(plan, review_sha256=_desk_digest(plan))
    except (KeyError, TypeError, AttributeError) as error:
        raise ValueError("Incomplete desk authorization or native status") from error


def desk_contract_bound(book, contract, now_ms):
    """A durably closed generation stays closed after a backward clock adjustment."""
    generation = contract["generation"]
    closed = book["revolving"]["closed_contract_generation"]
    expiry = contract["expires_at_ms"]
    if (contract["allocation_id"] != book["allocation_id"] or contract["strategy_id"] != book["strategy_id"]
            or type(generation) is not int or type(closed) is not int or not 0 <= closed <= generation
            or not 0 < generation < 2**63 or type(expiry) is not int or not 0 < expiry < 2**63):
        raise ValueError("Unverified contract generation or book")
    return generation > closed and expiry > now_ms


def _desk_task_funded(capital, task_id):
    """Keep an absent first draw distinct from a durable zero after return."""
    committed = capital["task_committed"]
    rules = capital["grant"]["task_limits"]
    if task_id not in rules or set(committed) - set(rules):
        raise ValueError("Unknown Task in funding history")
    known = task_id in committed
    used = decimal_cash(committed[task_id]) if known else decimal_cash("0")
    drawn = returned = principal = split = decimal_cash("0")
    complete = True
    for row in capital["allocations"]:
        if row["task_id"] != task_id:
            continue
        current = decimal_cash(row["principal"])
        principal += current
        source = row.get("principal_sources")
        if source is None:
            # A positive durable commitment already blocks first funding.
            # Never infer an absent or returned Task from a legacy projection.
            if not known or not used:
                raise ValueError("Missing original task commitment")
            complete = False
            continue
        initial = decimal_cash(source["initial"]) + decimal_cash(source["added"])
        moved = decimal_cash(source["split_in"]) - decimal_cash(source["split_out"])
        paid = decimal_cash(row["revolving"]["returned_principal"])
        if initial + moved - paid != current:
            raise ValueError("Inconsistent book principal history")
        drawn += initial
        returned += paid
        split += moved
    if complete and (bool(drawn) != known or split or drawn - returned != used or principal != used):
        raise ValueError("Inconsistent task commitment history")
    return known


def _desk_return_limit(capital, task_id, book):
    """Check the flat-book projection without using trading authority as a withdrawal limit."""
    revolving = book["revolving"]
    principal = decimal_cash(book["principal"])
    managed = decimal_cash(book["managed_principal"])
    trading = decimal_cash(book["trading_limit"])
    free = decimal_cash(book["free_cash"])
    surplus = decimal_cash(book["surplus"])
    known = _desk_task_funded(capital, task_id)
    committed = decimal_cash(capital["task_committed"][task_id]) if known else decimal_cash("0")
    if "refundable_principal" in book or "refundable_other_cash" in book:
        refundable = decimal_cash(book["refundable_principal"])
        other = decimal_cash(book["refundable_other_cash"])
        if refundable > managed or other != min(free, max(surplus, free - managed)) or refundable + other != free:
            raise ValueError("Inconsistent transfer settlement proof")
    elif free != managed + surplus:
        raise ValueError("Missing transfer settlement proof")
    allocated = decimal_cash(capital["allocated_principal"])
    grant = capital["grant"]
    task_limit = decimal_cash(grant["task_limits"][task_id]["max_principal"])
    if (not principal <= committed <= allocated
            or not _desk_off(grant["principal_limit"]) and (
                decimal_cash(capital["remaining_principal"]) != max(0, decimal_cash(grant["principal_limit"]) - allocated))
            or decimal_cash(capital["task_remaining"][task_id]) != max(0, task_limit - committed)
            or principal != managed + decimal_cash(revolving["principal_loss"])
            or trading != managed + surplus
            or decimal_cash(book["cash_within_book_limit"]) != min(trading, free)
            or book.get("net_realized_profit") is None):
        raise ValueError("Inconsistent desk principal or cash evidence")
    return free


def _transfer_parts(book, value):
    other = min(value, decimal_cash(book.get("refundable_other_cash", book["surplus"])))
    return format((value - other).normalize(), "f"), format(other.normalize(), "f")


def desk_principal_plan(svc, status, *, command_id, action, allocation_id, amount,
                        task_id=None, strategy_id=None, allow_additional_principal=None, now_ms=None):
    """The user enters total cash. Non-principal cash moves first."""
    if action not in ("ALLOCATE", "ADD_PRINCIPAL", "RETURN_PRINCIPAL"):
        raise ValueError("Unsupported desk principal action")
    return _desk_posting_plan(svc, status, command_id, action, allocation_id, amount,
                              task_id, strategy_id, allow_additional_principal, now_ms=now_ms)


def desk_split_plan(svc, status, *, command_id, source_allocation_id, allocations, now_ms=None):
    """Review one atomic transfer within the same authorized task."""
    return _desk_posting_plan(svc, status, command_id, "SPLIT", source_allocation_id, allocations=allocations, now_ms=now_ms)


def _desk_split_targets(capital, book, allocations):
    task = book["task_id"]
    grant = capital["grant"]
    scope = grant["principal_source"]
    if (not isinstance(allocations, list) or not 1 <= len(allocations) <= 2
            or task not in scope["rotation_tasks"]):
        raise ValueError("Specify one or two targets with approved task rotation")
    targets, destinations = [], []
    ids, strategies = {book["allocation_id"]}, {book["strategy_id"]}
    limit = _desk_return_limit(capital, task, book)
    total = decimal_cash("0")
    for row in allocations:
        if (not isinstance(row, dict)
                or set(row) != {"allocation_id", "strategy_id", "amount", "allow_additional_principal"}):
            raise ValueError("Specify the allocation, strategy, amount and top-up permission")
        allocation = _desk_label(row["allocation_id"])
        strategy = _desk_id(row["strategy_id"])
        additional = row["allow_additional_principal"]
        amount = decimal_cash(row["amount"])
        if (allocation in ids or strategy in strategies or strategy not in scope["strategies_by_task"][task]
                or type(additional) is not bool or not 0 < amount <= limit - total):
            raise ValueError("Invalid split destination, permissions or amount")
        matches = [b for b in capital["allocations"] if b["allocation_id"] == allocation or b["strategy_id"] == strategy]
        if matches:
            dst, = matches
            if (dst["allocation_id"] != allocation or dst["strategy_id"] != strategy or dst["task_id"] != task
                    or not additional
                    or grant["task_limits"][task]["allow_additional_principal"] is not True
                    or dst["allow_additional_principal"] is not additional
                    or dst["financial_revision"] != book["financial_revision"]
                    or dst.get("financial_view_unavailable_reason") or decimal_cash(dst["revolving"]["deficit"])
                    or decimal_cash(dst["deployed_capital"])):
                raise ValueError("Existing transfer destination is not eligible")
        else:
            dst = None
            if additional and not grant["task_limits"][task]["allow_additional_principal"]:
                raise ValueError("Split cannot expand top-up permission")
        total += amount
        ids.add(allocation)
        strategies.add(strategy)
        targets.append(dict(row, amount=format(amount.normalize(), "f")))
        destinations.append(dst)
    return targets, destinations, total


def _desk_exit_window(now_ms, expires_at_ms):
    if (type(now_ms) is not int or type(expires_at_ms) is not int
            or not 0 <= now_ms < expires_at_ms < 2**63 or expires_at_ms - now_ms > 60_000):
        raise ValueError("A desk exit must expire within the next 60 seconds")


def desk_exit_plan(svc, status, *, command_id, allocation_id, amount, now_ms, expires_at_ms):
    """Review a one-time return without renewing the grant or submitting a command."""
    _desk_exit_window(now_ms, expires_at_ms)
    return _desk_posting_plan(svc, status, command_id, "EXIT_PRINCIPAL", allocation_id, amount,
                              None, None, None, now_ms=now_ms, expires_at_ms=expires_at_ms)


def _desk_exit_inventory(svc, status, allocation_id, now_ms):
    """Read the original source and destination from a single controlled Spot STATUS."""
    try:
        if svc["mode"] != "LIVE_CONTROLLED" or svc["domain"]["product"] != "SPOT":
            raise ValueError("An inventory exit requires a controlled Spot desk")
        source = _desk_source(svc)
        grant = _confirmed_desk_grant(status, _desk_binding(svc, status), exit_at_ms=now_ms)
        _desk_check_terms(svc, source, grant)
        capital = status["capital"]
        balance = capital["source_balance"]
        revision = balance["financial_revision"]
        if (not grant["revoked"] or capital["pending"] is not None or status["workers"] != []
                or decimal_cash(capital["pending_return_principal"]) != 0
                or balance["book"] != source["book"] or balance["asset"] != source["settlement_asset"]
                or balance["funding_evidence_ready"] is not False or balance["exit_evidence_ready"] is not True
                or type(revision) is not int or not 0 <= revision < 2**63):
            raise ValueError("Unverified exit evidence for the revoked desk")

        _desk_label(allocation_id)
        books = capital["allocations"]
        book, = [b for b in books if b["allocation_id"] == allocation_id]
        owner, task = _desk_id(book["strategy_id"]), _desk_label(book["task_id"])
        instrument, asset = _desk_id(svc["domain"]["instrument"]), _desk_id(svc["base"])
        if (owner not in grant["principal_source"]["strategies_by_task"][task]
                or sum(b["strategy_id"] == owner for b in books) != 1
                or instrument not in grant["instruments"] or book.get("instrument", instrument) != instrument
                or asset == source["settlement_asset"] or "financial_view_unavailable_reason" in book
                or decimal_cash(book["revolving"]["deficit"]) != 0
                or type(book["financial_revision"]) is not int or book["financial_revision"] != revision):
            raise ValueError("Unverified Spot source book")
        contracts = [c for c in capital["contracts"] if c["strategy_id"] == owner or c["allocation_id"] == allocation_id]
        if len(contracts) > 1 or contracts and desk_contract_bound(book, contracts[0], now_ms):
            raise ValueError("Source contract must be closed or expired")

        inventory = status["inventory"]
        free = inventory["free_by_strategy"]
        if (inventory["instrument"] != instrument or inventory["asset"] != asset
                or type(inventory["financial_revision"]) is not int or inventory["financial_revision"] != revision
                or decimal_cash(free[owner]) <= 0):
            raise ValueError("Current free Spot inventory required")
        decimal_cash(free[source["book"]])
        return grant, balance, book, dict(instrument=instrument, asset=asset, financial_revision=revision,
                                         free_by_strategy={name: free[name] for name in (owner, source["book"])})
    except (KeyError, TypeError, AttributeError) as error:
        raise ValueError("Incomplete desk inventory exit evidence") from error


def desk_exit_position_available(svc, status, allocation_id):
    """Offer only the current instrument's free quantity for a revoked allocation."""
    _, _, book, inventory = _desk_exit_inventory(svc, status, allocation_id, time.time_ns() // 1_000_000)
    return dict(instrument=inventory["instrument"], asset=inventory["asset"],
                available=inventory["free_by_strategy"][book["strategy_id"]],
                financial_revision=str(inventory["financial_revision"]))


def desk_exit_position_plan(svc, status, *, command_id, allocation_id, instrument, asset, quantity,
                            financial_revision, now_ms, expires_at_ms):
    """Review a partial inventory return to the original Manual book without granting trading rights."""
    from copy import deepcopy
    _desk_exit_window(now_ms, expires_at_ms)
    grant, balance, book, inventory = _desk_exit_inventory(svc, status, allocation_id, now_ms)
    owner = book["strategy_id"]
    if (type(financial_revision) is not int or financial_revision != inventory["financial_revision"]
            or instrument != inventory["instrument"] or asset != inventory["asset"]
            or not 0 < decimal_cash(quantity) <= decimal_cash(inventory["free_by_strategy"][owner])):
        raise ValueError("Position return must match the reviewed instrument, revision and free quantity")
    request = dict(action="EXIT_POSITION", command_id=_desk_label(command_id), grant_id=grant["grant_id"],
                   grant_generation=grant["grant_generation"], allocation_id=allocation_id, instrument=instrument,
                   asset=asset, quantity=quantity.rstrip("0").rstrip(".") if "." in quantity else quantity,
                   financial_revision=financial_revision, expires_at_ms=expires_at_ms)
    # Mark prices may move without a financial revision. No valuation enters this transfer.
    allocation = {k: v for k, v in book.items() if k not in ("unrealized_profit", "unrealized_unavailable_reason")}
    plan = dict(operation="EXIT_POSITION", principal=grant["principal"], service_sha256=_desk_digest(svc),
                credential_revision=svc["venue"]["credential_revision"], task_id=book["task_id"], strategy_id=owner,
                grant=deepcopy(grant), source_balance=deepcopy(balance), allocation=deepcopy(allocation),
                inventory=inventory, request=request)
    return dict(plan, review_sha256=_desk_digest(plan))


def _desk_posting_plan(svc, status, command_id, action, allocation_id, amount=None,
                       task_id=None, strategy_id=None, allow_additional_principal=None, *,
                       now_ms=None, expires_at_ms=None, allocations=None):
    from copy import deepcopy
    if action != "SPLIT":
        value = decimal_cash(amount)
        if not 0 < value < decimal_cash(PERSONAL_UNBOUNDED):
            raise ValueError("Expected a finite positive principal amount")
    try:
        source = _desk_source(svc)
        binding = _desk_binding(svc, status)
        grant = _confirmed_desk_grant(status, binding, exit_at_ms=now_ms if action == "EXIT_PRINCIPAL" else None)
        _desk_check_terms(svc, source, grant)
        capital = status["capital"]
        balance = capital["source_balance"]
        if (action != "EXIT_PRINCIPAL" and capital.get("grant_expired") is not False
                or capital["pending"] is not None or decimal_cash(capital["pending_return_principal"]) != 0
                or balance["book"] != source["book"] or balance["asset"] != source["settlement_asset"]
                or type(balance["financial_revision"]) is not int or not 0 <= balance["financial_revision"] < 2**63):
            raise ValueError("Pending posting or unverified desk funding evidence")
        if action == "EXIT_PRINCIPAL":
            if balance["exit_evidence_ready"] is not True or balance["funding_evidence_ready"] is not False:
                raise ValueError("Native exit evidence is unavailable or inconsistent")
        elif balance["funding_evidence_ready"] is not True or balance.get("exit_evidence_ready", False) is not False:
            raise ValueError("Unverified desk funding evidence")
        request = dict(action=action, command_id=_desk_label(command_id),
                       grant_id=grant["grant_id"], grant_generation=grant["grant_generation"])
        if action == "SPLIT":
            request["source_allocation_id"] = _desk_label(allocation_id)
        else:
            request.update(allocation_id=_desk_label(allocation_id),
                           amount=amount.rstrip("0").rstrip(".") if "." in amount else amount)
        books = capital["allocations"]
        if not isinstance(books, list) or not isinstance(capital["task_committed"], dict):
            raise ValueError("Missing durable allocation history")
        matches = [row for row in books if row["allocation_id"] == allocation_id]
        book = None
        if action == "ALLOCATE":
            _desk_label(task_id)
            _desk_id(strategy_id)
            if (matches or any(row["strategy_id"] == strategy_id for row in books)
                    or type(allow_additional_principal) is not bool):
                raise ValueError("Use a new allocation and strategy with explicit top-up terms")
            request.update(task_id=task_id, strategy_id=strategy_id, allow_additional_principal=allow_additional_principal)
        else:
            if len(matches) != 1 or allow_additional_principal is not None:
                raise ValueError("An existing unique allocation with unchanged permissions is required")
            book = matches[0]
            if ((task_id is not None and task_id != book["task_id"])
                    or (strategy_id is not None and strategy_id != book["strategy_id"])):
                raise ValueError("Existing allocation ownership changed")
            task_id, strategy_id = _desk_label(book["task_id"]), _desk_id(book["strategy_id"])
            initial = (action == "ADD_PRINCIPAL" and book.get("first_inventory_funding") is True
                       and task_id not in capital["task_committed"])
            if (type(book["financial_revision"]) is not int or book["financial_revision"] != balance["financial_revision"]
                    or book.get("financial_view_unavailable_reason") or decimal_cash(book["revolving"]["deficit"])
                    or not initial and (book.get("net_realized_profit") is None or decimal_cash(book["deployed_capital"]))):
                raise ValueError("Reconcile the existing book before moving principal")
        scope = grant["principal_source"]
        task = grant["task_limits"][task_id]
        if strategy_id not in scope["strategies_by_task"][task_id]:
            raise ValueError("Strategy outside the approved task")
        # A zero commitment still records funding history after a complete return.
        known = _desk_task_funded(capital, task_id)
        off = _desk_off(grant["principal_limit"])
        if off:
            committed = decimal_cash(capital["allocated_principal"])
            if committed < 0 or committed != sum(decimal_cash(x) for x in capital["task_committed"].values()):
                raise ValueError("Unverified desk principal commitments")
            remaining = max(0, decimal_cash(svc["capital"]["cap"]) - committed)
        else:
            remaining = decimal_cash(capital["remaining_principal"])
        task_remaining = decimal_cash(capital["task_remaining"][task_id])
        if off and task_remaining != max(0, decimal_cash(task["max_principal"])
                                         - decimal_cash(capital["task_committed"].get(task_id, "0"))):
            raise ValueError("Inconsistent Task headroom")
        free = decimal_cash(balance["free"])
        if action == "SPLIT":
            request["allocations"], destinations, total = _desk_split_targets(capital, book, allocations)
        elif action in ("RETURN_PRINCIPAL", "EXIT_PRINCIPAL"):
            if value > _desk_return_limit(capital, task_id, book):
                raise ValueError("Return exceeds the available cash")
            request["amount"], request["other_cash"] = _transfer_parts(book, value)
            if action == "EXIT_PRINCIPAL":
                request.update(financial_revision=balance["financial_revision"], expires_at_ms=expires_at_ms)
        else:
            if (known or allow_additional_principal) and not task["allow_additional_principal"]:
                raise ValueError("Task does not allow further funding")
            if action == "ALLOCATE" and known and task_id not in scope["rotation_tasks"]:
                raise ValueError("Strategy rotation is not authorized for this task")
            if action == "ADD_PRINCIPAL" and not initial and book["allow_additional_principal"] is not True:
                raise ValueError("Existing allocation disallows additional principal")
            if source["product"] == "PREDICTION_CLAIM":
                free = min(free, decimal_cash(balance["funding_limit"]))
            if value > min(free, remaining, task_remaining, decimal_cash(task["max_principal"])):
                raise ValueError("Insufficient source cash or approved principal")
        now = time.time_ns() // 1_000_000 if now_ms is None else now_ms
        if action != "EXIT_PRINCIPAL" and not _desk_current(grant, now):
            raise ValueError("Grant no longer current at the posting review")
        affected = {strategy_id: book}
        if action == "SPLIT":
            affected.update((row["strategy_id"], dst) for row, dst in zip(request["allocations"], destinations))
        if type(now) is not int or now < 0 or any(w["strategy_id"] in affected for w in status["workers"]):
            raise ValueError("Check the account clock and stop the affected strategies before moving funds")
        for contract in capital["contracts"]:
            owner = contract["strategy_id"]
            if owner in affected:
                row = affected.pop(owner)
                if not row or desk_contract_bound(row, contract, now):
                    raise ValueError("Strategy contract still active or missing its original book")
                affected[owner] = None  # A second contract for this book is ambiguous.
        plan = dict(operation=action, principal=grant["principal"], service_sha256=_desk_digest(svc),
                    credential_revision=svc["venue"]["credential_revision"], task_id=task_id, strategy_id=strategy_id,
                    grant=deepcopy(grant), source_balance=deepcopy(balance), allocation=deepcopy(book),
                    remaining_principal=capital["remaining_principal"], task_remaining=capital["task_remaining"][task_id],
                    task_committed=capital["task_committed"].get(task_id), request=request)
        if off:
            plan["allocated_principal"] = capital["allocated_principal"]
        if action == "SPLIT":
            principal, other = _transfer_parts(book, total)
            plan.update(principal_amount=principal, other_cash=other, destinations=deepcopy(destinations))
        return dict(plan, review_sha256=_desk_digest(plan))
    except (KeyError, TypeError, AttributeError) as error:
        raise ValueError("Incomplete desk principal terms or native status") from error


def desk_principal_confirmation(plan, review_sha256):
    """Confirm the original preview. The service reconstructs the same digest before posting."""
    from copy import deepcopy
    original = {key: value for key, value in plan.items() if key != "review_sha256"}
    if (original.get("operation") not in ("ALLOCATE", "ADD_PRINCIPAL", "RETURN_PRINCIPAL", "SPLIT", "TRANSFER_POSITION")
            or plan.get("review_sha256") != review_sha256 or _desk_digest(original) != review_sha256):
        raise ValueError("Desk posting differs from the reviewed terms")
    return dict(action="CONFIRM_PRINCIPAL", command=deepcopy(original["request"]), review_sha256=review_sha256)


def desk_position_transfer_plan(svc, status, *, command_id, task_id, allocation_id, strategy_id,
                                instrument, asset, sources, financial_revision):
    """Review an explicit move of free inventory to a continuous strategy book.

    No cash, principal limit or spending capacity is created. The native service
    re-resolves every source book and rebuilds the same digest before posting.
    """
    from copy import deepcopy
    try:
        if type(financial_revision) is not int or not 0 <= financial_revision < 2**63:
            raise ValueError("Expected the current financial revision")
        source = _desk_source(svc)
        binding = _desk_binding(svc, status)
        grant = _confirmed_desk_grant(status, binding)
        _desk_check_terms(svc, source, grant)
        capital = status["capital"]
        balance = capital["source_balance"]
        if (capital.get("grant_expired") is not False or capital["pending"] is not None
                or decimal_cash(capital.get("pending_return_principal", "0")) != 0
                or balance["book"] != source["book"] or balance["asset"] != source["settlement_asset"]
                or type(balance["financial_revision"]) is not int
                or balance["financial_revision"] != financial_revision):
            raise ValueError("Pending posting or unverified desk funding evidence")
        if not isinstance(sources, list) or not 1 <= len(sources) <= 8:
            raise ValueError("Specify explicit source books and quantities")
        seen, request_sources = set(), []
        for row in sources:
            if not isinstance(row, dict) or set(row) != {"source_strategy", "quantity"}:
                raise ValueError("Each source requires source_strategy and quantity")
            name = _desk_id(row["source_strategy"])
            quantity = row["quantity"]
            if (name == strategy_id or name in seen or not isinstance(quantity, str)
                    or not re.fullmatch(r"(?:0|[1-9][0-9]{0,17})(?:[.][0-9]{1,8})?", quantity)
                    or decimal_cash(quantity) <= 0):
                raise ValueError("Invalid or duplicate position transfer source quantity")
            seen.add(name)
            if name != "desk-tickets":
                books = [row for row in capital["allocations"] if row["strategy_id"] == name]
                if len(books) != 1 or books[0]["task_id"] != task_id:
                    raise ValueError("Source book is outside the destination task")
            request_sources.append(dict(source_strategy=name,
                                        quantity=format(decimal_cash(quantity).normalize(), "f")))
        allocation = next((b for b in capital["allocations"] if b["allocation_id"] == allocation_id), None)
        if allocation is not None and (allocation["strategy_id"] != strategy_id
                                       or allocation["task_id"] != task_id):
            raise ValueError("Destination allocation belongs to another strategy or task")
        if allocation is None and any(b["strategy_id"] == strategy_id for b in capital["allocations"]):
            raise ValueError("Destination strategy already owns another allocation")
        request = dict(action="TRANSFER_POSITION", command_id=_desk_label(command_id),
                       grant_id=grant["grant_id"], grant_generation=grant["grant_generation"],
                       task_id=_desk_label(task_id), allocation_id=_desk_label(allocation_id),
                       strategy_id=_desk_id(strategy_id), instrument=instrument, asset=asset,
                       sources=request_sources, financial_revision=financial_revision)
        transfers = []
        for row in request_sources:
            book = next((b for b in capital["allocations"]
                         if b["strategy_id"] == row["source_strategy"]), None)
            transfers.append(dict(source_strategy=row["source_strategy"], quantity=row["quantity"],
                                  allocation_id=book["allocation_id"] if book else None,
                                  allocation=deepcopy(book)))
        plan = dict(operation="TRANSFER_POSITION", principal=grant["principal"],
                    service_sha256=_desk_digest(svc),
                    credential_revision=svc["venue"]["credential_revision"],
                    task_id=task_id, strategy_id=strategy_id, grant=deepcopy(grant),
                    source_balance=deepcopy(balance), allocation=deepcopy(allocation),
                    remaining_principal=capital["remaining_principal"],
                    task_remaining=capital["task_remaining"][task_id],
                    task_committed=capital["task_committed"].get(task_id), request=request)
        plan["financial_revision"] = financial_revision
        plan["transfer_sources"] = transfers
        return dict(plan, review_sha256=_desk_digest(plan))
    except (KeyError, TypeError, AttributeError) as error:
        raise ValueError("Incomplete desk position transfer terms or native status") from error


def desktop_funding_plan(svc, intent, strategy, state, *, reuse=False):
    """Bind a legacy unallocated-cash request to the exact scope shown for review."""
    if "principal_source" in (state.get("grant") or {}):
        raise ValueError("A desk grant cannot authorize a legacy funding or activation request")
    amount = intent["capital"]
    value = decimal_cash(amount)
    ceiling = decimal_cash(svc["capital"]["cap"])
    if not 0 < value <= ceiling or value >= decimal_cash(PERSONAL_UNBOUNDED):
        raise ValueError("Enter a finite allocation within the account ceiling")
    domain = svc["domain"]
    plan = dict(account=domain["account"], product=domain["product"], venue=domain["venue"],
                credential_revision=svc["venue"]["credential_revision"], asset=svc["quote"],
                source="UNALLOCATED", strategy=strategy, task_id="desktop",
                allocation="0" if reuse else amount, allocation_top_up=False)
    grant = state.get("grant")
    if grant is None:
        if reuse or state.get("allocations") or state.get("contracts") or state.get("task_committed"):
            raise ValueError("Missing original grant. Reconcile the existing books")
        # A proposed first grant is no larger than this explicitly reviewed draw.
        return dict(plan, action="AUTHORIZE", principal_limit=amount,
                    expires_at_ms=authorization_expiry_ns(intent["expires_at"])//1_000_000,
                    instruments=sorted(desk_routes(svc)),
                    task=dict(max_principal=amount, allow_additional_principal=False))
    if grant.get("revoked") is not False or grant["expires_at_ms"] <= time.time_ns()//1_000_000:
        raise ValueError("账户授权已过期或被撤销，请单独审核授权。 / Review the expired or revoked grant separately")
    task = grant.get("task_limits", {}).get("desktop")
    if not isinstance(task, dict) or type(task.get("allow_additional_principal")) is not bool:
        raise ValueError("The existing grant does not cover the desktop task")
    total = decimal_cash(grant.get("principal_limit"))
    task_cap = decimal_cash(task.get("max_principal"))
    if not 0 < task_cap <= total <= ceiling or total >= decimal_cash(PERSONAL_UNBOUNDED):
        raise ValueError("Review the original grant and task ceilings separately")
    if not reuse:
        committed = state.get("task_committed")
        if not isinstance(committed, dict):
            raise ValueError("Task history unavailable")
        used = decimal_cash(committed.get("desktop", "0"))
        if used > 0 and not task["allow_additional_principal"]:
            raise ValueError("Task does not allow additional principal")
        remaining = decimal_cash(state.get("remaining_principal"))
        if value > min(remaining, total, task_cap - used):
            raise ValueError("Insufficient unallocated principal or task allowance")
    return dict(plan, action="REUSE", principal_limit=grant["principal_limit"],
                expires_at_ms=grant["expires_at_ms"], instruments=sorted(grant["instruments"]), task=task)


def desktop_funding_summary(plan, zh):
    unit = plan["asset"]
    amount = plan["allocation"]
    total = plan["principal_limit"]
    task = plan["task"]["max_principal"]
    additional = plan["task"]["allow_additional_principal"]
    if zh:
        return (f"\n从未分配现金拨入 {amount} {unit} · 授权总额 {total} · 桌面任务上限 {task}"
                f"\n任务后续拨款{'允许' if additional else '禁止'} · 本次不追加已有分账")
    return (f"\nDraw {amount} {unit} from unallocated cash · Grant limit {total} · Desktop task limit {task}"
            f"\nFurther task draws {'allowed' if additional else 'disabled'} · No top-up")


class BookSubmissionError(ValueError):
    def __init__(self, stage, ref, detail):
        status, message = {
            "grant": ("GRANT_UNCONFIRMED", "Grant unconfirmed"),
            "allocate": ("AUTHORIZED_ALLOCATION_UNCONFIRMED", "Authorized, allocation unconfirmed"),
            "preflight": ("ALLOCATED_NOT_ACTIVATED", "Allocated, activation not submitted"),
            "activate": ("ALLOCATED_ACTIVATION_UNCONFIRMED", "Allocated, activation unconfirmed"),
        }[stage]
        self.book_result = dict(status=status, contract=ref, stage=stage)
        super().__init__(f"{message} · {ref} · {detail}")


def book_record(folder, name, row):
    # Each stage is immutable. A torn or missing reply never permits replay.
    with (folder/(name+".json")).open("x", encoding="utf8") as stream:
        json.dump(row, stream, sort_keys=True, allow_nan=False)
        stream.flush()
        os.fsync(stream.fileno())


def _book_folder(lane, ref, attempt):
    if type(attempt) is not int or attempt < 0:
        raise ValueError("Invalid review attempt")
    folder = lane / ("flow-"+ref+(f"-{attempt}" if attempt else ""))
    if folder.resolve() != folder:
        raise ValueError("Unexpected flow folder")
    return folder


def _desk_attempt(lane, ref, stage):
    # A lost reply is never a rejection. Keep every attempt immutable and the
    # native command ID stable when a fresh review follows a definite refusal.
    attempt = 0
    while True:
        folder = _book_folder(lane, ref, attempt)
        if not folder.exists():
            return attempt
        reply = folder/(stage+"-reply.json")
        if not reply.is_file() or document(reply).get("status") != "BLOCKED":
            raise ValueError("Already attempted. Check original receipt "+ref)
        attempt += 1


def _addition_receipt_matches(command, receipt):
    contract = command["contract"]
    addition = contract["definition"]["add_strategy_v1"]
    effect = receipt.get("effect")
    return (receipt.get("command_digest") == _desk_digest(command) and isinstance(effect, dict)
            and effect.get("add_strategy_v1") == addition
            and type(effect.get("grant_generation")) is int
            and effect["grant_generation"] == command["grant_generation"]
            and effect.get("contract_id") == contract["contract_id"])


def book_status(lane, svc, book, digest):
    """Called after the bridge verifies the review and current lane binding."""
    ref = book["contract"]
    if not re.fullmatch("desk-[0-9a-f]{32}", ref):
        raise ValueError("Invalid contract reference")
    folder = _book_folder(lane,ref,book.get("attempt",0))
    if document(folder/"review.json") != dict(review=digest, book=book):
        raise ValueError("Book review differs")
    commands = {}
    stages = {}
    for name in ("grant", "allocate", "preflight", "activate"):
        path = folder/(name+".json")
        if not path.exists():
            stages[name] = dict(status="NOT_SUBMITTED")
            continue
        command = document(path)
        prefix = {"grant":"grant-", "allocate":"alloc-"}.get(name,"")
        if command.get("command_id")!=prefix+ref or command.get("grant_generation")!=book["grant"]:
            raise ValueError("Command binding differs")
        if name in ("preflight","activate"):
            args = {k:v for k,v in command.items() if k!="action"}
            if sha256(json.dumps(args,sort_keys=True).encode()).hexdigest()!=book["activation_sha256"]:
                raise ValueError("Activation differs from the original review")
        if name != "preflight":
            commands[name] = command
        reply = folder/(name+"-reply.json")
        stages[name] = dict(status="UNKNOWN",command_id=command["command_id"])
        if reply.exists():
            try:
                stages[name].update(document(reply))
            except ValueError:
                pass
    query = dict(action="STATUS",desktop_commands=list(commands.values()),grant_generation=book["grant"],
                 grant_id=book["funding"].get("grant_id") or "desk-"+sha256(svc["timeline"].encode()).hexdigest()[:24])
    response = _desk_control(lane, query)
    if (response.get("status")=="UNBOUND" and book["renew"] and set(commands)=={"grant"}
            and stages["grant"]["status"]!="DURABLE"):
        return dict(contract=ref,stages=stages,worker=None,projection="UNBOUND")
    if response.get("status")!="OK" or "receipts" not in response:
        raise ValueError("Original command receipts unavailable")
    for name, command in commands.items():
        found = next((r for r in response["receipts"] if r["receipt"]["command_id"]==command["command_id"]),None)
        if found:
            if (name == "activate" and "add_strategy_v1" in book["funding"]
                    and found.get("status") == "DURABLE"
                    and not _addition_receipt_matches(command, found["receipt"])):
                raise ValueError("Strategy addition receipt differs from the reviewed command")
            stages[name].update(found)
        elif stages[name].get("status")=="DURABLE":
            raise ValueError("Recorded receipt missing from the original service")
    worker = None
    if stages["activate"]["status"]=="DURABLE" and ref in response["current_contracts"]:
        worker = next((w for w in response["workers"] if w["strategy_id"]==book["strategy"]),None)
    return dict(contract=ref, stages=stages, worker=worker, funding=book["funding"])


def personal_book(lane, svc, intent, request, expires, review, *, submit=False):
    """Add a continuous strategy under the original static operator's grant."""
    if intent["kind"] != "CONTINUOUS":
        raise ValueError(SINGLE_ACCOUNT_REQUIRED)
    mode = svc['mode']
    if mode == "LIVE" and svc["domain"]["product"] != "PERP":
        raise ValueError("A static cash service cannot enroll another strategy. Use Funding on a new private account.")
    desk = 'private-operator'
    scope = {k:svc['domain'][k] for k in ('venue','instrument','product')}
    routes = desk_routes(svc)
    scope['instrument'] = request['execution_scope']['instrument']
    symbol=scope["instrument"]
    new_symbol=(scope["venue"]=="binance" and scope["product"] in ("SPOT","PERP")
                and symbol not in routes and symbol.endswith(svc["quote"])
                and re.fullmatch("[A-Z0-9]{1,20}",symbol[:-len(svc["quote"])]) is not None)
    if request['execution_scope'] != scope or symbol not in routes and not new_symbol:
        raise ValueError("This contract requires a different execution route")
    strategy = request['manifest']['strategy_id']
    if scope['product']=='PERP':
        fixed={r['instrument']:r['strategies'] for r in svc['domain'].get('spot_instruments',[])}
        if (svc['domain'].get('margin_policy')!='FIXED_USDM_BOOKS_V1' or not new_symbol and fixed.get(scope['instrument'])!=[strategy]
                or mode=='LIVE' and svc['domain'].get('position_mode','ONE_WAY')!='ONE_WAY'):
            raise ValueError('Unconfirmed perpetual market assignment or wallet scope')
    if strategy in {g['strategy_id'] for g in svc['execution_authorizations']}:
        raise ValueError('The original strategy already owns this book')
    if mode not in NATIVE_MODE or not re.fullmatch('[a-f0-9]{64}',review):
        raise ValueError('Invalid execution binding')
    ref = 'desk-'+review[:32]
    pool = 'desk-'+sha256(svc['timeline'].encode()).hexdigest()[:24]
    key = 'book-'+sha256(strategy.encode()).hexdigest()[:24]
    cap = svc['capital']['cap']
    amount = intent['capital']
    if not 0 < decimal_cash(amount) <= decimal_cash(cap):
        raise ValueError('Requested allocation exceeds the owner limit')
    def call(action, data):
        with TemporaryDirectory(dir=lane) as tmp:
            path = Path(tmp)/'command.json'
            write(path, data)
            return capital_command(argparse.Namespace(input=path,capital_action=action,lane=lane,
                principal=desk,capability=None,execution_id=None,grant_id=None,grant_generation=None))
    try:
        result = _desk_control(lane, dict(action="STATUS"))
        if result.get("status") == "UNBOUND":
            state = {}
        elif result.get("status") == "OK" and result["capital"]["projection"] == "DURABLE":
            state = result["capital"]
        else:
            raise ValueError(result.get("reason", "Account reconciliation pending"))
    except (ValueError, subprocess.TimeoutExpired) as exc:
        raise ValueError(f"Check My contracts → original service / recovery. No new service created. {exc}") from exc
    grant = state.get('grant')
    if grant and "principal_source" in grant:
        raise ValueError("A desk grant cannot authorize a legacy funding or activation request")
    if grant and (grant['grant_id']!=pool or grant['revoked']):
        raise ValueError('Original account grant is revoked or belongs to another owner')
    if any(c["strategy_id"] == strategy for c in state.get("contracts", [])):
        raise ValueError("Use a distinct strategy ID. A running strategy cannot be overwritten")
    book = next((b for b in state.get('allocations',[]) if b['strategy_id']==strategy),None)
    if book and (book['allocation_id'] != key or decimal_cash(book['principal']) != decimal_cash(amount)):
        raise ValueError('This book already has a different principal. No top-up was made')
    if book and book.get("task_id") != "desktop":
        raise ValueError("Existing book belongs to another task")
    funding = desktop_funding_plan(svc, intent, strategy, state, reuse=bool(book))
    expiry_ms = expires//1_000_000
    grant_number = grant['grant_generation'] if grant else 1
    renew = funding["action"] == "AUTHORIZE"
    if not renew and (svc['domain']['instrument'] if new_symbol else symbol) not in grant.get('instruments',[]):
        raise ValueError('Instrument outside the existing reviewed account window')
    if not renew and grant['expires_at_ms'] < expiry_ms:
        raise ValueError('Contract exceeds the confirmed account window. Choose an earlier expiry')
    context = dict(grant_id=pool,grant_generation=grant_number)
    payload = dict(**context,command_id=ref,allocation_id=key,contract_id=ref,generation=1,
                   kind="CONTINUOUS",expires_at_ms=expiry_ms,strategy_request=request)
    if "wind_down" in intent:
        payload["wind_down"]=intent["wind_down"]
    if "restart_policy_v1" in intent:
        payload["restart_policy_v1"] = intent["restart_policy_v1"]
    if new_symbol:
        payload["personal_symbol_v1"]=dict(base=symbol[:-len(svc["quote"])],quote=svc["quote"],
            primary_owner=static_operator_grant(svc)["strategy_id"],
            owner=strategy,fee_upper_bps=svc["fee_bps"])
    exact = capital_contract(payload,mode)
    preview = dict(contract=ref, strategy=strategy, generation=1, grant=grant_number,
                   allocate=not book, renew=renew, funding=funding)
    preview["activation_sha256"] = sha256(json.dumps(exact,sort_keys=True).encode()).hexdigest()
    if new_symbol:
        preview.update(instrument=symbol,symbol_binding=payload["personal_symbol_v1"])
    if len(routes)>1:
        preview.update(instrument=scope['instrument'],instruments=sorted(routes))
    if not submit:
        return preview
    if submit != preview or expiry_ms <= time.time_ns()//1_000_000:
        raise ValueError('Account changed since review. Refresh the contract')
    folder = lane / ("flow-"+ref)
    try:
        folder.mkdir()
    except FileExistsError as exc:
        raise ValueError("Already attempted. Check original receipt "+ref) from exc
    digest = sha256(json.dumps([review,preview],sort_keys=True).encode()).hexdigest()
    book_record(folder,"review",dict(review=digest,book=preview))
    def checked(stage,doc,expected="DURABLE"):
        if stage=="grant":
            command = dict(doc["lanes"][0]["request"],action="AUTHORIZE",grant_id=pool)
            command["expires_at_ms"] = authorization_expiry_ns(command.pop("expires_at"))//1_000_000
        elif stage in ("preflight","activate"):
            command = dict(exact,action="ACTIVATE_CONTRACT")
        else:
            command = dict(doc,action="ALLOCATE")
        book_record(folder,stage,command)
        try:
            result = call(stage,doc)
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            raise BookSubmissionError(stage,ref,"Check original receipt") from exc
        if stage=="grant" and result.get("status")=="OK":
            result = result["members"][0]["reply"]
        evidence = {k:result[k] for k in ("status","reason","code","receipt","command_id","command_digest","expires_at_ms") if k in result}
        book_record(folder,stage+"-reply",evidence)
        if (result.get("status")!=expected or
                (expected=="DURABLE" and (result.get("receipt") or {}).get("command_id")!=command["command_id"])):
            detail = result.get("reason") or result.get("code") or "Check original receipt"
            raise BookSubmissionError(stage,ref,detail)
        return result
    if renew:
        asset=svc['quote']
        member=dict(lane=str(lane),account_id=svc['domain']['account'],credential_revision=svc['venue']['credential_revision'],
                    asset=asset,principal=desk,**dict(scope,instrument=svc['domain']['instrument']),request=dict(command_id='grant-'+ref,grant_generation=grant_number,
                    instruments=funding["instruments"],principal_limit=funding["principal_limit"],
                    expires_at=intent["expires_at"],
                    task_limits={funding["task_id"]:funding["task"]}))
        if scope['product']=='PERP':
            member['request']['account_liability']='FULL_USD_M_WALLET'
        checked('grant',dict(batch_id=pool,asset_limits={asset:funding["principal_limit"]},lanes=[member]))
    if not book:
        checked('allocate',dict(**context,command_id='alloc-'+ref,allocation_id=key,strategy_id=strategy,
                    amount=funding['allocation'],allow_additional_principal=funding['allocation_top_up'],task_id=funding['task_id'],
                    **({'pending_symbol':scope['instrument']} if new_symbol and scope['product']=='PERP' else {})))
    pre=checked('preflight',payload,'PREFLIGHTED')
    if pre.get("command_id")!=ref or pre["activation_arguments"]!=exact or pre["expires_at_ms"]<=time.time_ns()//1_000_000:
        raise BookSubmissionError("preflight",ref,"Preflight expired or changed")
    activated = checked("activate", pre["activation_arguments"])
    return dict(status="CONTRACT_COMMITTED", strategy=strategy, contract=ref, receipt=activated["receipt"])


def ticket_risk_summary(service,zh):
    lim=service["limits"]
    names=[("min_order_notional","最低金额","Minimum"),("max_order_notional","单笔上限","Order cap"),
           ("max_in_flight_notional","在途上限","In flight"),("max_position_notional","持仓上限","Position cap"),
           ("max_account_position_notional","全账户持仓上限","Account position cap"),
           ("max_open_orders","活动单上限","Open orders"),("price_band_bps","价格带 bps","Band bps")]
    evidence = account_limit_evidence(service)
    return "\n" + " · ".join(f"{cn if zh else en} {_limit_label(evidence[key], zh)}"
                            for key, cn, en in names if key in lim)


def desk_contract_binding(lane, intent):
    # Personal owners have no static worker.json.
    return personal_fingerprint(lane, ["desk-contract/1", intent, True])


def _desk_control(lane, request):
    with TemporaryDirectory(dir=lane) as temp:
        path = Path(temp)/"command.json"
        write(path, request)
        return native("myrmeon-control", "--config", str(lane/"control.json"), "--action", "capital",
                      "--principal", "private-operator", "--request", str(path))


class DeskFundingPending(ValueError):
    """A capital posting can outpace the next owner account observation."""


def _account_book_id(owner, grant, task, strategy):
    # Stable across reviews, financial revisions and renewals of the same grant.
    return "book-" + _desk_digest(["account-book/1", owner, grant["grant_id"], task, strategy])[:32]


def _desk_strategy_rows(capital, strategy):
    if capital.get("truncated", False) is not False or "task_id" in capital:
        raise ValueError("Complete desk status required for contract review")
    try:
        rows = []
        for key in ("allocations", "contracts"):
            if not isinstance(capital[key], list):
                raise ValueError("Incomplete desk projection")
            rows.append([row for row in capital[key] if row["strategy_id"] == strategy])
        books, previous = rows
        if len(books) > 1 or len(previous) > 1 or previous and not books:
            raise ValueError("Ambiguous strategy book")
        return books, previous
    except (KeyError, TypeError) as error:
        raise ValueError("Incomplete desk projection") from error


def _desk_book_mode(book, previous):
    # Cash and P&L cannot identify a book's funding policy. The durable
    # contract, including a closed predecessor, supplies the permission.
    definition = previous[0].get("definition") if previous else {}
    account_task = book.get("account_task_v1")
    if (not isinstance(definition, dict)
            or previous and previous[0]["allocation_id"] != book["allocation_id"]
            or "shared_quote_v1" in definition and definition["shared_quote_v1"] != "ACCOUNT_FREE"
            or book["revolving"].get("account_free_v1", False) is not (account_task is not None)
            or definition.get("account_task_v1") != account_task
            or account_task is not None and (account_task != book["task_id"]
                or definition.get("shared_quote_v1") != "ACCOUNT_FREE" or decimal_cash(book["managed_principal"]))):
        raise ValueError("Unverified strategy book funding mode")
    return account_task, account_task is None and definition.get("shared_quote_v1") == "ACCOUNT_FREE"


def _desk_idle_start(snapshot, revision):
    """Only the private writer can attest an uninterrupted interval ending at revision."""
    if type(revision) is not int or not 0 <= revision < 2**63:
        raise ValueError("Invalid desk financial revision")
    if "idle_from_revision" not in snapshot:
        return revision
    start = snapshot["idle_from_revision"]
    if type(start) is not int or not 0 <= start < revision:
        raise ValueError("Invalid desk idle decision interval")
    return start


def _desk_contract(args, lane, svc, intent, request, expires):
    """Activate an attribution book or reuse an existing book under its own mandate."""
    scope = {k:svc["domain"][k] for k in ("venue","product","instrument")}
    # additional_contract verifies the selected static route or registered
    # claim. The grant must independently include this exact instrument.
    if (scope["product"] == "PREDICTION_CLAIM"
            or request["execution_scope"]["instrument"] in desk_routes(svc)):
        scope["instrument"] = request["execution_scope"]["instrument"]
    instrument = scope["instrument"]
    strategy = _desk_id(request["manifest"]["strategy_id"])
    if request["execution_scope"] != scope or strategy == "desk-tickets":
        raise ValueError("Strategy and account market differ")
    _cash_terms(intent)
    binding = desk_contract_binding(lane, intent)
    status = _desk_control(lane, dict(action="STATUS"))
    owner = _desk_binding(svc, status)
    if args.confirm:
        rules = request["program"]["rules"]
        action = rules[0]["action"] if rules else {}
        if action.get("kind") == "CUSTOM_STRATEGY" and action.get("language") in ("PYTHON", "RUST_PROCESS"):
            args.callback_profile(action, lane=lane)
    # Controlled desktops may activate only under an existing grant.
    flow = getattr(args, "initial_flow", None) if svc["mode"] == "LIVE" else None
    if flow:
        result = flow(args, lane, svc, intent, request, expires, status, owner, binding)
        if result is not None:
            return result
    if status.get("status") == "UNBOUND":
        raise ValueError(f"请先在资金页为策略 {strategy} 授权本金，再预览合同。 / Authorize principal for {strategy} in Funding first, then review the contract.")
    grant = _confirmed_desk_grant(status, owner)
    _desk_check_terms(svc, _desk_source(svc), grant)
    capital = status["capital"]
    balance = capital["source_balance"]
    groups = grant["principal_source"]["strategies_by_task"]
    tasks = [k for k, ids in groups.items() if strategy in ids]
    expiry = expires // 1_000_000
    adding = not tasks
    if adding:
        # A transfer, an existing book or a follow-up to an earlier capital
        # review must never acquire another permission through activation.
        if (len(groups) != 1 or intent.get("position_transfer") is not None
                or getattr(args, "initial_amount", None) is not None or hasattr(args, "require_existing_book")):
            raise ValueError(f"策略 {strategy} 不在当前授权内。仅可在任务唯一时通过新策略合同增补，不可同时划拨。"
                             f" / Strategy {strategy} is outside this grant. Check Funding. "
                             "Adding a strategy requires a single existing task and no transfer.")
        tasks = list(groups)
    if (capital.get("grant_expired") is not False or instrument not in grant["instruments"]
            or not _desk_off(grant["expires_at_ms"]) and expiry > grant["expires_at_ms"]
            or expiry <= time.time_ns() // 1_000_000):
        raise ValueError("策略、市场或期限超出本金授权。 / Strategy, instrument or expiry outside the principal grant.")
    task = tasks[0]
    transfer = intent.get("position_transfer")
    if transfer is not None:
        transfer = _position_transfer_terms(transfer)
    books, previous = _desk_strategy_rows(capital, strategy)
    if adding and books:
        raise ValueError("策略已有分账，请核对原授权。 / Check the existing strategy book and its grant.")
    if balance.get("funding_evidence_ready") is False:
        raise DeskFundingPending("请等待资金核对完成。 / Wait for the owner to verify funding.")
    if (capital["pending"] is not None or decimal_cash(capital["pending_return_principal"])
            or balance["funding_evidence_ready"] is not True or balance["book"] != "desk-tickets"
            or balance["asset"] != svc["quote"] or status.get("truncated", False) is not False
            or previous and (previous[0].get("grant_id") != grant["grant_id"]
                             or type(previous[0].get("grant_generation")) is not int
                             or not 0 < previous[0]["grant_generation"] <= grant["grant_generation"]
                             or desk_contract_bound(books[0], previous[0], time.time_ns()//1_000_000))
            or any(w["strategy_id"] == strategy for w in status["workers"])):
        raise ValueError("账户未就绪或策略已有合同，请核对原记录。 / Account pending or strategy in use. Check the original receipt.")
    book = books[0] if books else None
    if book is None and flow:
        result = flow(args, lane, svc, intent, request, expires, status, owner, binding, task)
        if result is not None:
            return result
    if book is None:
        if transfer is not None or getattr(args, "require_existing_book", False):
            raise ValueError("Expected the original funded book")
        allocation = _account_book_id(owner, grant, task, strategy)
        if any(b["allocation_id"] == allocation for b in capital["allocations"]):
            raise ValueError("Account book identity conflict")
        account_task, legacy_shared = task, False
    else:
        allocation = book["allocation_id"]
        account_task, legacy_shared = _desk_book_mode(book, previous)
        takeover = decimal_cash(book.get("deployed_capital") or "0") > 0
        if (book["task_id"] != task or book.get("instrument",instrument) != instrument
                or type(book.get("financial_revision")) is not int
                or book["financial_revision"] != balance.get("financial_revision")
                or book.get("financial_view_unavailable_reason") or decimal_cash(book["revolving"]["deficit"])
                or (account_task is not None or legacy_shared) and getattr(args, "initial_amount", None) is not None
                or account_task is None and decimal_cash(book["trading_limit"]) <= 0 and not takeover):
            raise ValueError("分账归属、余额或结算不符。 / Check allocation, balance and reconciliation.")
    cap = intent["max_order"]
    generation = previous[0]["generation"]+1 if previous else 1
    current = balance.get("financial_revision")
    start = _desk_idle_start(capital, current)
    reviewed = args.reviewed_book.get("funding", {}).get("financial_revision") if args.confirm else current
    if type(reviewed) is not int or not start <= reviewed <= current:
        raise ValueError("账户资金记录已变化，请重新预览合同。 / Account changed. Review the contract again.")
    # Keep the attempt identity stable even if an idle tick follows a lost reply.
    ref = "desk-"+_desk_digest([binding, owner, grant["grant_id"], grant["grant_generation"],
                                allocation, generation, start])[:32]
    payload = dict(grant_id=grant["grant_id"], grant_generation=grant["grant_generation"],
                   command_id=ref, allocation_id=allocation, contract_id=ref, generation=generation,
                   kind="CONTINUOUS", expires_at_ms=expiry, strategy_request=request)
    if "wind_down" in intent:
        payload["wind_down"] = intent["wind_down"]
    if "restart_policy_v1" in intent:
        payload["restart_policy_v1"] = intent["restart_policy_v1"]
    if transfer is not None:
        payload["position_transfer"] = transfer
    exact = capital_contract(payload, svc["mode"], desk_limits=dict(max_order=cap),
                             account_task=account_task, legacy_shared=legacy_shared,
                             add_strategy_grant_sha256=_desk_digest(grant) if adding else None)
    contract = exact["contract"]
    funding = dict(action="DESK_REUSE", task_id=task, allocation_id=allocation,
                   grant_id=grant["grant_id"], asset=svc["quote"], manual_free=balance["free"],
                   financial_revision=reviewed, grant_sha256=_desk_digest(grant),
                   balance_sha256=_desk_digest(dict(balance, financial_revision=reviewed)),
                   book_sha256=_desk_digest(dict(book, financial_revision=reviewed) if book is not None else None))
    if adding:
        funding["add_strategy_v1"] = contract["definition"]["add_strategy_v1"]
    if book is not None:
        funding.update(managed=book["managed_principal"], loss=book["revolving"]["principal_loss"],
                       surplus=book["surplus"], free=book["free_cash"])
    if legacy_shared:
        funding["shared_quote_v1"] = "ACCOUNT_FREE"
    if account_task is not None:
        funding.update(account_task_v1=account_task, config_digest=contract["config_digest"],
                       principal_limit=grant["principal_limit"],
                       task_limit=grant["task_limits"][task]["max_principal"])
    preview = dict(contract=ref, strategy=strategy, generation=generation, grant=grant["grant_generation"],
                   allocate=False, renew=False, funding=funding, instrument=instrument,
                   activation_sha256=sha256(json.dumps(exact,sort_keys=True).encode()).hexdigest())
    stage = "activate"
    preview["attempt"] = _desk_attempt(lane, ref, stage)
    zh = args.language == "zh"
    command = dict(exact, action="ACTIVATE_CONTRACT")
    if args.confirm:
        pre = args.reviewed_book.get("preflight", {})
    else:
        pre = _desk_control(lane, dict(action="PREFLIGHT", command=command))
    # STATUS and PREFLIGHT are separate reads. Keep both original revisions
    # and the exact nonce-bound challenge. Never preflight again on confirmation.
    revision = pre.get("financial_revision")
    if (pre.get("status") != "PREFLIGHTED" or pre.get("command_id") != ref
            or pre.get("command_digest") != _desk_digest(command)
            or not _desk_idle_start(pre, revision) <= reviewed <= revision
            or args.confirm and revision > current
            or not isinstance(pre.get("review_sha256"), str)
            or not re.fullmatch("[0-9a-f]{64}", pre["review_sha256"])
            or type(pre.get("expires_at_ms")) is not int
            or not time.time_ns()//1_000_000 < pre["expires_at_ms"] <= expiry):
        raise ValueError("合同预检未通过或已过期。 / Contract preflight unavailable, changed or expired. "+str(pre.get("reason","")))
    preview["preflight"] = pre
    dispatch = dict(action="CONFIRM_CONTRACT", command=command, review_sha256=pre["review_sha256"])
    title = ("确认后允许该策略交易，复用原账本，不补亏、不扣款。" if zh else
             "Authorize this strategy to trade using its existing book. No top-up or new debit.")
    if account_task is not None:
        title = ("按订单预占账户可用资金，保留策略分账，不预划本金。" if zh else
                 "Reserve available account cash per order. Keep a separate strategy ledger without prefunding.")
        total = "OFF" if _desk_off(grant["principal_limit"]) else grant["principal_limit"]
        detail = (f"授权上限 {total} · 任务 {task} 上限 {funding['task_limit']}" if zh else
                  f"Grant cap {total} · Task {task} cap {funding['task_limit']}") + " " + svc["quote"]
    else:
        detail = (f"在管本金 {funding['managed']} · 本金损失 {funding['loss']} · 账内盈余 {funding['surplus']} · 空闲现金 {funding['free']}" if zh else
                  f"Managed principal {funding['managed']} · Loss {funding['loss']} · Surplus {funding['surplus']} · Free cash {funding['free']}")
    digest = sha256(json.dumps([binding,preview],sort_keys=True).encode()).hexdigest()
    result = dict(lane=str(lane), review_sha256=digest, book=preview, strategy=strategy, desk_activation=True)
    if not args.confirm:
        lines = [title, f"{svc['domain']['account']} · {scope['venue']} · {scope['product']} · {instrument}",
                 f"{strategy} · {request['manifest']['strategy_version']}",
                 *([] if account_task is not None else
                   [("本次从 Manual 划拨 0 " if zh else "Transfer from Manual: 0 ")+svc["quote"]]),
                 (f"单笔上限 {cap}" if zh else f"Order cap {cap}")+" "+svc["quote"],
                 detail, _continuous_permissions(intent, zh, shared_cash=account_task is not None or legacy_shared),
                 ("合同截止 " if zh else "Contract expiry ")+intent["expires_at"],
                 ticket_risk_summary(svc,zh).strip(),
                 "Manifest SHA-256 "+contract["manifest_digest"], "Program SHA-256 "+contract["program_digest"],
                 "Config SHA-256 "+contract["config_digest"]]
        if adding:
            end = grant["expires_at_ms"]
            until = "OFF" if _desk_off(end) else datetime.fromtimestamp(
                end / 1000, timezone.utc).astimezone().isoformat(timespec="milliseconds")
            lines[:0] = [
                (f"将策略 {strategy} 加入任务 {task}，并激活本合同。" if zh else
                 f"Add strategy {strategy} to task {task} and activate this contract."),
                (f"当前授权 {grant['grant_id']} · 第 {grant['grant_generation']} 代 · 截止 {until}" if zh else
                 f"Current grant {grant['grant_id']} · Generation {grant['grant_generation']} · Expires {until}"),
                ("授权期限和额度不变。新策略与原策略共用任务额度，原合同、订单和预占不变。" if zh else
                 "Grant limits and expiry stay unchanged. Strategies share the task cap. "
                 "Existing contracts, orders and reservations stay in place."),
            ]
        if account_task is None:
            lines.append("可使用账内现有及后续可用盈余，受资金及风险限额约束。" if zh else
                         "Current and future available surplus can be traded within funding and risk limits.")
        if "fee_upper_bps" in intent:
            lines.append(("合同费率上限 " if zh else "Contract fee limit ") + str(intent["fee_upper_bps"]) + " bps")
        deadline = datetime.fromtimestamp(pre["expires_at_ms"]/1000,timezone.utc).astimezone()
        lines.append(("预检确认截止 " if zh else "Confirm before ")+deadline.isoformat(timespec="milliseconds"))
        if "market" in intent:
            lines.append(f"{intent['outcome']} · {intent['asset_id']} · tick {intent['tick_size']}")
        if "wind_down" in intent:
            lines.append(("退场 " if zh else "Wind-down ")+json.dumps(intent["wind_down"], sort_keys=True))
        if transfer is not None:
            lines.append(("持仓划拨（无新增现金） " if zh else "Position transfer (no new cash): ")
                         + json.dumps(transfer["sources"], ensure_ascii=False, sort_keys=True)
                         + " -> " + strategy)
        return dict(result,status="REVIEW_REQUIRED",summary="\n".join(lines+[digest]))
    if args.confirm!=digest or args.reviewed_book!=preview or binding!=desk_contract_binding(lane,intent):
        raise ValueError("账户或合同条款已变化，请重新预览。 / Reviewed desk or contract changed. Refresh before submission.")
    folder = _book_folder(lane,ref,preview["attempt"])
    try:
        folder.mkdir()
    except FileExistsError as exc:
        raise ValueError("Already attempted. Check original receipt "+ref) from exc
    book_record(folder,"review",dict(review=digest,book=preview))
    book_record(folder,"preflight",dispatch["command"])
    book_record(folder,"preflight-reply",pre)
    book_record(folder,stage,dispatch["command"])
    args.begin_submission()
    try:
        reply = _desk_control(lane,dispatch)
    except (OSError,ValueError,subprocess.SubprocessError) as exc:
        raise BookSubmissionError(stage,ref,"Check original receipt") from exc
    book_record(folder,stage+"-reply",reply)
    if (reply.get("status") != "DURABLE" or (reply.get("receipt") or {}).get("command_id") != ref
            or adding and not _addition_receipt_matches(command, reply["receipt"])):
        raise BookSubmissionError(stage,ref,reply.get("reason","Check original receipt"))
    return dict(result, status="CONTRACT_COMMITTED", contract=ref, receipt=reply["receipt"])


def additional_contract(args, lane, intent, account, expires):
    """Reuse only the identified launched account binding."""
    if intent["kind"] != "CONTINUOUS":
        raise ValueError(SINGLE_ACCOUNT_REQUIRED)
    svc = document(lane/"service.json")
    require_current_service(svc)
    desk = any(row.get("strategy") == "desk-tickets" for row in svc.get("allocations", []))
    if desk:
        if not getattr(args,"personal_desktop",False) or not args.start:
            raise ValueError("Desktop continuous contract required")
        if not manual_authority(svc):
            raise ValueError(REINITIALIZE_REQUIRED)
        _desk_source(svc)
    else:
        if svc["domain"]["product"] != "PERP":
            raise ValueError("Static cash openings cannot add grants. Use a fresh private account and Funding.")
        try:
            static_operator_grant(svc)
        except ValueError as exc:
            raise ValueError(f"Original account identity could not be confirmed. {exc}") from exc
    mode = account.get("environment", "LIVE")
    if mode == "LIVE_CONTROLLED":
        resolve = getattr(args, "controlled_desk", None)
        market = {key: svc["domain"][key] for key in ("venue", "product")}
        if (not desk or not resolve or svc["mode"] != mode or "capital_fixture_authority_dir" in svc
                or getattr(args, "initial_amount", None) is not None or "position_transfer" in intent
                or account.get("controlled_service_sha256") != _desk_digest(svc)
                or resolve(args.account, market) != (lane, account)):
            raise ValueError("Expected the original authorized controlled desk without a transfer")
    if (mode not in NATIVE_MODE or svc["mode"] != mode or svc["domain"]["account"]!=account["account_id"]
            or svc["venue"]["credential_revision"]!=account["revision"]
            or document(lane/"control.json")["principal"]!="private-operator"):
        raise ValueError("Original account identity or credential revision differs")
    if svc['domain']['product']=='PERP' and svc['domain'].get('margin_policy')!='FIXED_USDM_BOOKS_V1':
        raise ValueError("This account uses an exclusive margin contract")
    if "additional_markets" in intent:
        raise ValueError("Additional markets must be declared on the original service")
    if intent.get("execution",{}).get("inventory"):
        raise ValueError("Additional contracts cannot import inventory")
    fee = svc["fee_bps"]
    registered = None
    if svc["domain"]["product"] == "PREDICTION_CLAIM":
        claim = next((row for row in svc["venue"]["claims"] if row["asset_id"] == intent.get("asset_id")), None)
        if claim is None and desk:
            strategy = intent["strategy"]
            selected = strategy.get("request", strategy)["execution_scope"]["instrument"]
            reply = _desk_control(lane, dict(action="STATUS", claim_instrument=selected))
            _desk_binding(svc, reply)
            registered = claim = reply.get("registered_claim")
        if not claim or claim["asset_id"] != intent.get("asset_id"):
            raise ValueError("The selected outcome is not registered on this account")
        fee = claim["fee_upper_bps"]
    if "fee_upper_bps" in intent:
        cap = intent["fee_upper_bps"]
        if type(cap) is not int or not 0 <= cap <= 10000:
            raise ValueError("Expected a fee ceiling in integer basis points")
        if fee > cap:
            raise ValueError("市场费率超出合同上限。 / Market fee exceeds the contract limit.")
    spec, request = connection_plan(dict(intent, fee_upper_bps=fee), account, expires, reuse=True)
    proposed = spec["service"]
    route = request["execution_scope"]["instrument"]
    routes = desk_routes(svc)
    new_symbol=(svc["domain"]["venue"]=="binance" and route not in routes
                and getattr(args,"personal_desktop",False) and proposed["domain"]["product"]==svc["domain"]["product"]
                and route==proposed["base"]+svc["quote"])
    claims = proposed["venue"].get("claims", [])
    if registered and route == proposed["domain"]["instrument"]:
        routes[route] = route
    if not new_symbol and routes.get(route) != proposed["base"]:
        raise ValueError("该账户未绑定此交易路径。 / No compatible account route")
    for claim in claims:
        original = registered or next((c for c in svc["venue"]["claims"] if c["asset_id"] == claim["asset_id"]), None)
        if (not original or claim_market(original) != claim_market(claim)
                or decimal_cash(original["tick_size"]) != decimal_cash(claim["tick_size"])):
            raise ValueError("市场或价格步长已变化。 / Reviewed market or tick differs")

    if desk:
        limits = svc["limits"]
        cap = decimal_cash(intent["max_order"])
        if (route != proposed["domain"]["instrument"] or route not in routes
                or proposed["quote"] != svc["quote"]
                or proposed["domain"]["product"] != svc["domain"]["product"]
                or (not claims and proposed["fee_bps"] != svc["fee_bps"])
                or not decimal_cash(limits.get("min_order_notional","0")) <= cap <= min(
                    decimal_cash(limits["max_order_notional"]), decimal_cash(limits["max_in_flight_notional"]))
                or decimal_cash(limits.get("max_position_notional","0")) != decimal_cash(proposed["limits"].get("max_position_notional","0"))):
            raise ValueError("市场、费率或限额与账户不一致。 / Account market, fees or limits differ."
                             +ticket_risk_summary(svc,args.language=="zh"))
        return _desk_contract(args,lane,svc,intent,request,expires)
    if (svc.get("perp")!=proposed.get("perp") or (not claims and svc["fee_bps"]!=proposed["fee_bps"])
            or svc["quote"]!=proposed["quote"]
            or any(decimal_cash(svc["limits"].get(key,"0"))!=decimal_cash(proposed["limits"].get(key,"0"))
                   for key in ("max_order_notional","max_in_flight_notional","max_position_notional"))):
        raise ValueError("市场、费率或限额与原账户不一致。 / Market, fees or limits differ from the running service. Keep the original risk settings"
                         +ticket_risk_summary(svc,args.language=="zh")+f" · {svc['fee_bps']} bps")
    if svc["domain"]["venue"]=="binance" and not new_symbol:
        parsed={"reader_bindings":[]}
        for name in ["reader",*account_readers(document(lane/"supervisor.json"))]:
            checked=native("myrmeon-control","validate-lane",str(lane/"service.json"),str(lane/(name+".json")))
            parsed["reader_bindings"].extend(checked["reader_bindings"])
        for src in request["manifest"]["source_bindings"]:
            if not any(all(b.get(k)==src.get(k) for k in ("venue","product","channel","instrument","alias","schema_version"))
                       and src["required_depth"]<=b["required_depth"] for b in parsed["reader_bindings"]):
                raise ValueError("Strategy binding unavailable on the original Reader")
    inspection = lane_command(argparse.Namespace(command="live-inspect",lane=lane))["lane"]
    if inspection["account_id"]!=account["account_id"]:
        raise ValueError("Service identity changed")
    binding = connection_id(lane,intent,True)
    preview = personal_book(lane,svc,intent,request,expires,binding)
    digest = sha256(json.dumps([binding,preview],sort_keys=True).encode()).hexdigest()
    result = dict(lane=str(lane),review_sha256=digest,book=preview,strategy=preview["strategy"])
    if not args.confirm:
        summary = dict(inspection,instrument=route,capital_cap=intent["capital"],strategy_grants=[dict(strategy_id=preview["strategy"],
                       strategy_version=request["manifest"]["strategy_version"],
                       expires_at_ns=expires//1_000_000*1_000_000)])
        display = live_review_text(dict(lane=summary),request,args.language=="zh")
        display += ticket_risk_summary(svc,args.language=="zh")
        if new_symbol:
            display += ("\n新增标的与归属 " if args.language=="zh" else "\nNew symbol and owner ") + route+" · "+preview["strategy"]
        if "fee_upper_bps" in intent:
            display += ("\n合同费率上限 " if args.language=="zh" else "\nContract fee limit ") + str(intent["fee_upper_bps"])+" bps"
        if claims:
            display += fee_scope_summary(svc,args.language=="zh")
        display += desktop_funding_summary(preview["funding"], args.language=="zh")
        display += "\n" + _continuous_permissions(intent, args.language=="zh")
        if preview["renew"]:
            display += ("\n首次授权截止 " if args.language=="zh" else "\nNew grant expires ") + intent["expires_at"]
        if "wind_down" in intent:
            display += ("\n按本合同退场 " if args.language=="zh" else "\nContract wind-down ") + json.dumps(intent["wind_down"],sort_keys=True)
        if svc['domain']['product']=='PERP':
            display += margin_review(svc,args.language=="zh")
        if preview["renew"] and "instruments" in preview:
            display += ("\n分账标的范围 " if args.language=="zh" else "\nBook scope ") + json.dumps(preview["instruments"],ensure_ascii=True)
        return dict(result,status="REVIEW_REQUIRED",summary=display+"\n"+digest)
    if digest!=args.confirm or binding!=connection_id(lane,intent,True):
        raise ValueError("The reviewed account or contract changed")
    if hasattr(args,"begin_submission"):
        args.begin_submission()
    return {**result,**personal_book(lane,svc,intent,request,expires,binding,submit=preview)}


_RECOVERY_REASON_TEXT = {
    "WAITING_FOR_ACCOUNT_AND_JOURNAL": "等待账户与账本同步",
    "STOP_REMAINS_ACTIVE": "停止保护仍生效",
    "VENUE_RECONCILIATION_REQUIRED": "需核对交易所历史成交、终态和账户快照",
    "VENUE_RECONCILIATION_INCOMPLETE": "场所证据尚未核清",
    "OPEN_RESPONSIBILITIES": "仍有未决订单、预留或仓位",
    "STOP_CHANGED": "持久停止记录已变化，当前不能自动解除",
    "STOP_EVIDENCE_UNAVAILABLE": "无法核实本次停止的持久证据，停止保护仍生效",
    "RECOVERY_SCOPE_BLOCKED": "当前恢复范围与持久记录不符",
    "AWAITING_ACCOUNT_AND_JOURNAL": "等待账户与账本同步",
    "ACCOUNT_EVIDENCE_EXPIRED": "账户证据已过期",
}


def _report_for(lane, pid):
    path = lane / "supervisor-report.json"
    try:
        report = document(path)
        if report.get("pid") != pid or not report.get("launch_id"):
            return None
        return report, path.stat().st_mtime_ns
    except (OSError, ValueError):
        return None


def _safe_reason(row):
    if not isinstance(row, dict):
        return None
    for key in ("reason", "code", "restore_reason"):
        value = row.get(key)
        if isinstance(value, str) and re.fullmatch(r"[A-Z][A-Z0-9_]{1,95}", value):
            return value
    return None


_RECOVERY_CONFLICTS = {
    "EXTERNAL_WALLET_ORDER_UNRESOLVED": ("钱包中有未归属的订单", "Unattributed wallet order"),
    "EXTERNAL_SPOT_OBLIGATION_UNRESOLVED": ("有未归属的现货订单", "Unattributed spot order"),
    "EXTERNAL_WALLET_FILL_UNRESOLVED": ("钱包中有未归属的成交", "Unattributed wallet fill"),
    "WALLET_FILL_INDEX_DISAGREEMENT": ("钱包成交记录不一致", "Wallet fill records disagree"),
    "SPOT_OPEN_SET_MISMATCH": ("现货挂单记录不一致", "Open spot order records disagree"),
    "SPOT_HISTORY_IDENTITY_CONFLICT": ("现货历史订单标识冲突", "Spot order identities conflict"),
}


_ISOLATION_FAILURES = {
    "HISTORY_ATTEMPT_UNAVAILABLE",
    "ORDER_HOLDS_UNVERIFIED",
    "ACCOUNT_RESOURCES_UNVERIFIED",
    "REVIEW_BINDING_CHANGED",
    "REVIEW_WORKER_FAILED",
    "REVIEW_SOURCE_UNAVAILABLE",
    "FUNDING_INVENTORY_UNVERIFIED",
    "ORDER_BINDING_UNVERIFIED",
    "WALLET_OPEN_INVENTORY_UNVERIFIED",
    "WALLET_TRADES_UNVERIFIED",
    "WALLET_LOGS_UNVERIFIED",
    "WALLET_EXECUTION_CONFLICT",
    "WALLET_FILL_HISTORY_UNVERIFIED",
    "HISTORY_IDENTITY_CONFLICT",
    "HISTORY_ID_COLLISION",
    "HISTORY_FEE_DENOMINATION",
    "HISTORY_PRICE_MISMATCH",
    "HISTORY_AMOUNT_INVALID",
    "HISTORY_POSITION_INVALID",
    "HISTORY_CAPACITY",
    "HISTORY_RECEIPT_MISSING",
    "HISTORY_AMOUNT_CONFLICT",
    "HISTORY_POSITION_CONFLICT",
    "TRADE_PAGES_INCOMPLETE",
    "WALLET_CAPACITY",
    "EXTERNAL_WALLET_FILL_UNRESOLVED",
}

_ISOLATION_RESULTS = {
    "CHECKING", "RETRY_PENDING", "RESERVES_RETAINED", "RECONCILED",
    "EVIDENCE_CHANGED", "SHARED_PROOF_REQUIRED", "AWAITING_EVIDENCE",
}


def _recovery_count(value):
    return type(value) is int and 0 <= value <= 2**53 - 1


_REVIEW_DIAGNOSTICS = {
    "shared_dependency": {
        "RECOVERY_SHARED_CONFLICT",
        "JOURNAL_INTEGRITY_FAULT",
        "HISTORICAL_FINANCIAL_INPUT_PENDING",
        "STOP_EFFECTIVE",
        "VENUE_REPORTS_PENDING",
        "GATEWAY_DISCONNECTED",
        "SERVICE_BACKPRESSURE",
        "CLIENT_RANGE_UNAVAILABLE",
        "PENDING_ORDER_INSTALL",
        "PREDICTION_REDEMPTION_PENDING",
        "EXTERNAL_ORDER_RECONCILIATION_REQUIRED",
        "FILL_RECONCILIATION_REQUIRED",
        "ORDER_DISCREPANCY_UNRESOLVED",
        "ACCOUNT_OBSERVATION_UNRESOLVED",
        "SETTLEMENT_EVIDENCE_REQUIRED",
    },
    "history_status": {"PENDING", "CHECKING", "RETRY_PENDING", "AWAITING_EVIDENCE", "VERIFIED", "CONFLICT"},
    "stage": {"LOCAL_HISTORY", "ORDER_BINDING", "OPEN_INVENTORY", "TRADE_PAGES", "CHAIN_RECEIPTS", "FINAL_REVALIDATION"},
    "scope": {"ORDER", "POSITION", "ACCOUNT", "HISTORY"},
    "field": {"venue_order_id", "native_trade_id", "fee_asset", "price", "qty", "fee", "gross_quote", "claim_position", "fills", "orders", "order_status", "order_holds", "funding_inventory", "open_orders", "trades", "next_cursor", "receipts", "chain_logs", "evidence", "worker", "intent", "instrument", "side", "transactions", "pages"},
}


def _order_isolation(data):
    """Keep retry progress and reserved order count separate from a recovery verdict."""
    if not isinstance(data, dict):
        return {}
    fields = {key: data[key] for key in ("held_count", "attempts", "retry_after_ms",
                                                "legacy_missing_position", "legacy_missing_gross",
                                                "history_attempts", "history_retry_after_ms")
              if _recovery_count(data.get(key))}
    for key in ("retrying", "retryable", "history_shared_conflict"):
        if type(data.get(key)) is bool:
            fields[key] = data[key]
    for key, allowed in _REVIEW_DIAGNOSTICS.items():
        value = data.get(key)
        if isinstance(value, str) and value in allowed:
            fields[key] = value
    ref = data.get("local_ref")
    if isinstance(ref, str) and re.fullmatch(r"(?:order-[0-9]{1,10}(?:/fill-[0-9]{1,10})?|fill-[0-9]{1,10})", ref):
        fields["local_ref"] = ref
    failure = data.get("last_failure")
    if isinstance(failure, str) and failure in _ISOLATION_FAILURES:
        fields["last_failure"] = failure
    result = data.get("last_result")
    if isinstance(result, str) and result in _ISOLATION_RESULTS:
        fields["last_result"] = result
    return fields


def shared_history_conflict(review):
    return (review.get("history_shared_conflict") is True
            or review.get("shared_dependency") == "RECOVERY_SHARED_CONFLICT"
            or (review.get("history_status") == "CONFLICT" and review.get("history_shared_conflict") is not False))


def _review_notice(context):
    """Render only bounded recovery fields. Provider payloads stay outside stderr."""
    review = _order_isolation(context.get("order_isolation"))
    stop = context.get("active_stop")
    lines = []
    if stop in ("MAINTENANCE", "EMERGENCY"):
        lines.append(f"停止仍生效 / STOP active: {stop}")
    if review:
        lines.append("最近一次旧单核对 / Latest order check: " + json.dumps(review, sort_keys=True))
        if shared_history_conflict(review):
            lines.append("共享账户记录冲突，交易受限。 / Shared account conflict. Trading restricted.")
        elif review.get("history_status") == "CONFLICT":
            lines.append("仅相关持仓受限，其他订单逐笔核验。 / Affected position restricted. Other orders are checked individually.")
        elif review.get("history_status") and review.get("history_status") != "VERIFIED":
            lines.append("后台历史补查未完成。 / Background history review incomplete.")
        if "AWAITING_EVIDENCE" in (review.get("last_result"), review.get("history_status")):
            lines.append("请核对原始证据后刷新账号连接状态。 / Verify original evidence, then refresh the account connection.")
        elif review.get("history_status") == "RETRY_PENDING" or (
                review.get("last_result") == "RETRY_PENDING" and review.get("retrying")):
            lines.append("后台将自动重试。 / Automatic retry pending.")
    return "\n".join(lines)


def personal_order_scope(status):
    """A verified native restriction can precede the owner's explicit resume."""
    return (status.get("recovery_basis") == "ORDER_RESERVES_RETAINED"
            and status.get("economic_restore_complete") is False
            and status.get("personal_review_ready") is True
            and status.get("mode") in ("LIVE", "LIVE_CONTROLLED")
            and type(status.get("restore_epoch")) is int and status["restore_epoch"] > 1
            and isinstance(status.get("writer_instance_id"), str) and bool(status["writer_instance_id"]))


def personal_review_ready(status):
    """Only the bound personal order path can use a narrow native review grant."""
    if status.get("recovery_basis") != "ORDER_RESERVES_RETAINED":
        return status.get("economic_restore_complete") is True
    return (personal_order_scope(status)
            and status.get("stopped") is False and status.get("gateway_stopped") is False
            and status.get("send_control") == "AUTHORIZED"
            and type(status.get("auth_generation")) is int
            and type(status.get("gateway_auth_generation")) is int
            and status["auth_generation"] == status["gateway_auth_generation"])


def personal_recovery_scope(status):
    """Return only the recovery facts a personal client may display."""
    if not isinstance(status, dict):
        return {}
    scope = {}
    # A legacy Service may supply only the reason. A narrower recovery
    # always requires current resources, including after a correction ACK.
    reason = status.get("stop_reason")
    if (status.get("stopped") is True or status.get("gateway_stopped") is True) and isinstance(reason, str):
        if "emergency" in reason.lower():
            scope["active_stop"] = "EMERGENCY"
        elif reason.startswith("maintenance-upgrade-"):
            scope["active_stop"] = "MAINTENANCE"
    isolation = _order_isolation(status.get("order_isolation"))
    if isolation:
        scope["order_isolation"] = isolation
    if status.get("recovery_basis") == "ORDER_RESERVES_RETAINED":
        scope.update(recovery_basis="ORDER_RESERVES_RETAINED", current_resources_required=True,
                     personal_review_ready=personal_review_ready(status))
    elif (status.get("recovery_basis") == "PERSONAL_LIABILITY_ONLY"
            or status.get("restore_reason") == "PERSONAL_LIABILITY_RECOVERED_CURRENT_RESOURCES_REQUIRED"):
        scope.update(recovery_basis="PERSONAL_LIABILITY_ONLY", current_resources_required=True)
    elif status.get("current_resources_required") is True:
        scope["current_resources_required"] = True
    proof = status.get("recovery_proof")
    if isinstance(proof, dict):
        flags = {key: proof[key] for key in ("local_order_coverage", "account_history", "reverse_inventory")
                 if type(proof.get(key)) is bool}
        if flags:
            scope["recovery_proof"] = flags
    return scope


_ORDER_CHECK_REASONS = {
    "invalid canonical JSON: missing string field id": "ORDER_LOOKUP_NO_ID",
    "ORDER_LOOKUP_NO_ID": "ORDER_LOOKUP_NO_ID",
    "ORDER_LOOKUP_NOT_FOUND": "ORDER_LOOKUP_NOT_FOUND",
    "ORDER_LOOKUP_PAGING_UNVERIFIED": "ORDER_LOOKUP_PAGING_UNVERIFIED",
    "ORDER_LOOKUP_IDENTITY_CONFLICT": "ORDER_LOOKUP_IDENTITY_CONFLICT",
    "read-only CLOB status 401": "ORDER_LOOKUP_AUTH",
    "read-only CLOB status 403": "ORDER_LOOKUP_DENIED",
    "read-only CLOB status 451": "ORDER_LOOKUP_DENIED",
    "read-only CLOB rate limited": "ORDER_LOOKUP_RATE_LIMIT",
    "read-only CLOB is in rate-limit backoff": "ORDER_LOOKUP_RATE_LIMIT",
    "Binance order or fill history unverified": "ORDER_HISTORY_UNVERIFIED",
    "unverified prediction wallet history": "ORDER_HISTORY_UNVERIFIED",
}


def _order_review(diagnostic):
    """Return only safe counts and known diagnostic classes for the original recovery."""
    liability = diagnostic.get("liability_recovery")
    if not isinstance(liability, dict):
        return {}
    result = {key: liability[key] for key in ("unknown_count", "conflict_count")
              if _recovery_count(liability.get(key)) and liability[key] > 0}
    reasons = set()
    orders = liability.get("orders")
    if isinstance(orders, list):
        for row in orders:
            if not isinstance(row, dict) or row.get("status") not in ("UNKNOWN", "CONFLICT"):
                continue
            reason = row.get("issue")
            if isinstance(reason, str):
                reason = reason.removeprefix("invalid input: ").removeprefix("Polymarket: ")
                if reason in _ORDER_CHECK_REASONS:
                    reasons.add(_ORDER_CHECK_REASONS[reason])
    if reasons:
        result["reasons"] = sorted(reasons)
    return result


def _recovery_evidence(lane, epoch=None, writer_instance_id=None, *, order_review=None):
    """Presentation-only tags; the native recovery result remains authoritative."""
    try:
        diagnostic = document(lane / "service-status.recovery.json")
        if (not isinstance(diagnostic, dict) or type(epoch) is not int or epoch < 1
                or type(diagnostic.get("current_epoch")) is not int or diagnostic["current_epoch"] != epoch
                or not isinstance(writer_instance_id, str) or not writer_instance_id
                or diagnostic.get("writer_instance_id") != writer_instance_id):
            return [], []
        if order_review is not None:
            order_review.update(_order_review(diagnostic))
        differences = diagnostic.get("witness_differences")
        if not isinstance(differences, list):
            return [], []
        tags = []
        for prefix, label in (("VENUE_TAPE:", "VENUE_TAPE"), ("TERMINAL_WITNESS:", "TERMINAL_WITNESS"),
                              ("ACCOUNT_WITNESS:", "ACCOUNT_WITNESS"),
                              ("NATIVE_RECOVERY_EVIDENCE:", "NATIVE_QUERY_FAILED"),
                              ("EXTERNAL_ACCOUNT_WITNESS_REQUIRED:", "EXTERNAL_ACCOUNT_WITNESS_REQUIRED")):
            if any(isinstance(row, str) and row.startswith(prefix) for row in differences):
                tags.append(label)
        # Expose only fixed categories, never identifiers or free-form collector messages.
        issues = {row for row in differences if isinstance(row, str)}
        conflicts = [name for name in _RECOVERY_CONFLICTS if "LIABILITY_COLLECTION: " + name in issues]
        for code in ("WALLET_FILL_HISTORY_UNVERIFIED", "WALLET_OPEN_INVENTORY_UNVERIFIED",
                     "USD_M_HISTORY_UNVERIFIED", "LOCAL_CLIENT_INVENTORY_UNVERIFIED"):
            if "LIABILITY_COLLECTION: " + code in issues:
                tags.append(code)
        if not order_review and any(row.startswith("LIABILITY_ORDER: ") for row in issues):
            tags.append("ORDER_REVIEW_REQUIRED")
        return tags, conflicts
    except (OSError, ValueError, TypeError):
        return [], []


def _missing_recovery_evidence(lane, epoch=None, writer_instance_id=None):
    return _recovery_evidence(lane, epoch, writer_instance_id)[0]


def _db_failure(code, *, retryable, message, launch_id, reported_at_ns, database):
    return RecoveryFault(
        code, message,
        phase="database", component="journal", retryable=retryable,
        launch_id=launch_id, reported_at_ns=reported_at_ns,
        detail={"database": database, "automatic_start": False},
    )


def _failed_start(lane, pid, *, database=None):
    """Classify only the report stamped with this recovery attempt's exact PID."""
    observed = _report_for(lane, pid)
    if observed is None:
        return RecoveryFault(
            "RECOVERY_START_UNREPORTED",
            "原服务启动器已退出，但没有留下本轮可验证的状态报告。未提交新订单。请核对原账户日志后重试。 / Original service launcher exited without a current report. No new order was submitted. Check the original account log before retrying.",
            phase="launch", component="supervisor", retryable=True,
        )
    report, reported_at = observed
    launch_id = report["launch_id"]
    rows = report.get("components")
    rows = rows if isinstance(rows, dict) else {}
    candidates = []
    for name in ("journal", "service", "reader", "worker", *rows.keys()):
        row = rows.get(name)
        if name not in [item[0] for item in candidates] and isinstance(row, dict) and (
                row.get("status") not in (None, "READY", "STARTING")
                or row.get("state") in ("FAILED", "BLOCKED")):
            candidates.append((name, row))
    if not candidates:
        candidates = [(name, row) for name, row in rows.items()
                      if isinstance(row, dict) and row.get("status") != "READY"]
    name, row = candidates[0] if candidates else ("supervisor", {})
    text = " ".join(str(row.get(key) or "") for key in ("detail", "reason", "message")).lower()
    upstream = _safe_reason(row)
    base = dict(launch_id=launch_id, reported_at_ns=reported_at, database=database)
    if name == "journal" and any(token in text for token in ("pg ", "postgres", "database", "schema", "login", "server")):
        sqlstate = re.search(r"(?:pg server|sqlstate)[ :]*([0-9a-z]{5})", text)
        state = sqlstate.group(1).upper() if sqlstate else ""
        if state in ("28P01", "28000") or "password authentication failed" in text or "pg auth:" in text:
            return _db_failure(
                "RECOVERY_DB_AUTH_REJECTED", retryable=True,
                message="交易数据库拒绝了原账户的登录。本次恢复未进入订单提交。请核对原数据库角色与认证后重试。 / Database rejected the saved login. No order was submitted by this recovery. Restore the original role/authentication and retry.",
                **base,
            )
        if state == "3D000" or ("database" in text and "does not exist" in text):
            return _db_failure(
                "RECOVERY_DB_DATABASE_MISSING", retryable=False,
                message="交易数据库中没有原账户所需的数据库。本次恢复未提交订单，也没有新建空库。请恢复原数据库后重试。 / The original database is missing. No order was submitted and no empty database was created. Restore the original database before retrying.",
                **base,
            )
        if state == "42501" or "permission denied" in text or "insufficient_privilege" in text:
            return _db_failure(
                "RECOVERY_DB_PERMISSION_DENIED", retryable=True,
                message="数据库拒绝了原账户的访问或建表权限。本次恢复未进入订单提交。请恢复原角色的权限后重试。 / Database permission was denied. No order was submitted. Restore the original role permissions and retry.",
                **base,
            )
        if any(token in text for token in ("pg schema", "pg load stream", "pg verify", "journal epoch", "durable prefix", "ledger", "identity")):
            return _db_failure(
                "RECOVERY_DB_TARGET_MISMATCH", retryable=False,
                message="数据库已连接，但表结构或原账本身份不匹配。本次恢复未进入订单提交。请确认连接的是原账户的数据库与账本。 / Database connected but schema or ledger identity differs. No order was submitted. Verify the original database and ledger.",
                **base,
            )
        if state in ("57P03", "53300") or "pg driver:" in text or "pg io:" in text or "pg connect:" in text or "connection refused" in text:
            return _db_failure(
                "RECOVERY_DB_UNREACHABLE", retryable=True,
                message="交易数据库未连接。本次恢复未进入订单提交，也不会重发原订单。请启动已配置的数据库后重试。 / Database unavailable. This recovery submitted and replayed no order. Start the configured database and retry.",
                **base,
            )
        return _db_failure(
            "RECOVERY_DATABASE_REJECTED", retryable=False,
            message="原账户的 Journal 未能连接并核实数据库。本次恢复未进入订单提交。请查看脱敏诊断后重试。 / The original Journal could not verify the database. No order was submitted by this recovery. Check the diagnosis before retrying.",
            **base,
        )
    if name == "service":
        label = _RECOVERY_REASON_TEXT.get(upstream, "账户服务受阻")
        return RecoveryFault(
            "RECOVERY_SERVICE_BLOCKED", f"{label}（{upstream or 'SERVICE_NOT_READY'}）。本次恢复未提交新订单，原订单不会被重放。 / Service recovery is blocked; no new order was submitted and no old order was replayed.",
            phase="service", component="service", retryable=False,
            launch_id=launch_id, reported_at_ns=reported_at,
            detail={"reason": upstream},
        )
    if name in rows and name != "supervisor":
        return RecoveryFault(
            "RECOVERY_COMPONENT_FAILED", f"启动组件 {name} 未就绪。本次恢复未进入订单提交，原订单不会被重放。 / Component {name} did not become ready. No new order was submitted and no old order was replayed.",
            phase="startup", component=name, retryable=True,
            launch_id=launch_id, reported_at_ns=reported_at,
            detail={"reason": upstream},
        )
    return RecoveryFault(
        "RECOVERY_START_BLOCKED", "原服务启动未确认。本次恢复未进入订单提交，原订单不会被重放。请核对当前启动报告后重试。 / Original service startup was not confirmed. No new order was submitted and no old order was replayed.",
        phase="startup", component="supervisor", retryable=True,
        launch_id=launch_id, reported_at_ns=reported_at, detail={"reason": upstream},
    )


def _start_timeout(lane, pid, process_alive):
    """Classify a readiness timeout without treating an unreadable/stale report as current."""
    report = _report_for(lane, pid)
    last = None
    if report is not None:
        rows = report[0].get("components")
        if isinstance(rows, dict):
            last = next((name for name, row in rows.items()
                         if isinstance(row, dict) and row.get("status") != "READY"), None)
    return RecoveryFault(
        "RECOVERY_START_TIMEOUT",
        "原账户服务在限定时间内未确认就绪，启动器可能仍在运行。本次恢复未提交新订单，原订单不会被重放。请先核对原账户状态，不要重复启动第二个写入者。 / Startup was not confirmed in time; the launcher may still be running. No new order was submitted and none was replayed. Check the original account before retrying.",
        phase="startup", component=last or "supervisor", retryable=not process_alive,
        launch_id=report[0].get("launch_id") if report else None,
        reported_at_ns=report[1] if report else None,
        detail={"process_alive": process_alive},
    )


def control_query_fault(error):
    timed_out = isinstance(error, (subprocess.TimeoutExpired, TimeoutError)) or re.search(
        r"timeout|timed out|time[ _-]?out|os error (?:10060|110)\b|超时", str(error), re.I)
    return RecoveryFault(
        "CONTROL_QUERY_TIMEOUT" if timed_out else "CONTROL_QUERY_UNVERIFIED",
        "无法确认账户状态，未提交新订单。请在交易账户栏点击「重试查询」。 / "
        "Account status unconfirmed. No new order submitted. Use Retry query in the trading account bar.",
        phase="account", component="service", retryable=True, submitted=False,
    )


def _recovery_budget(deadline, limit):
    if deadline is None:
        return limit
    remaining = deadline-time.monotonic()
    if remaining <= 0:
        raise RecoveryFault("RECOVERY_SYNC_TIMEOUT", "恢复超时，请先核对账户状态。 / Recovery timed out. Check account status before retrying.",
                            phase="account",component="service",retryable=True)
    return min(limit, remaining)


def _confirm_personal_status(lane, before, deadline):
    timeout = _recovery_budget(deadline,3)
    try:
        current = native("myrmeon-control","--config",str(lane/"control.json"),"--action","status",timeout=timeout)
    except (OSError,ValueError,subprocess.SubprocessError) as exc:
        raise RecoveryFault("RECOVERY_CONTROL_UNAVAILABLE","无法核实恢复状态，请核对原账户。 / Recovery status unavailable. Check the original account.",
                            phase="account",component="service",retryable=True) from exc
    if (any(type(before.get(k)) is not int or type(current.get(k)) is not int or before[k]!=current[k]
            for k in ("restore_epoch","auth_generation"))
            or type(current.get("gateway_auth_generation")) is not int
            or current["gateway_auth_generation"] != current["auth_generation"]
            or before.get("writer_instance_id")!=current.get("writer_instance_id")):
        raise RecoveryFault("RECOVERY_SCOPE_BLOCKED","恢复期间服务身份或授权发生变化。 / Service identity or authorization changed during recovery.",
                            phase="account",component="service")
    if (current.get("send_control")!="AUTHORIZED" or current.get("stopped") is not False
            or current.get("gateway_stopped") is not False or not personal_review_ready(current)):
        raise RecoveryFault("RECOVERY_STOP_REMAINS_ACTIVE" if current.get("stopped") or current.get("gateway_stopped")
                            else "RECOVERY_ACCOUNT_NOT_READY","账户尚未就绪，请核对停止保护和恢复状态。 / Account not ready. Check STOP and recovery status.",
                            phase="account",component="service",detail=personal_recovery_scope(current))
    _recovery_budget(deadline,3)
    return current


def resume_personal_account(lane, *, deadline=None):
    """Explicit private workbench recovery. Never create or repeat an order."""
    if deadline is None:
        deadline = time.monotonic()+112
    with _owner_recovery_lock(lane):
        launch = _resume_owner_locked(lane, personal=True, deadline=deadline-3)
        if launch is None:
            # Already running. Pin its report before issuing explicit recovery,
            # but let the service diagnose missing evidence even without a report.
            try:
                report = document(lane/"supervisor-report.json")
            except (OSError, ValueError):
                report = {}
            launch = report.get("pid"), report.get("launch_id"), None
        before = _resume_personal_locked(lane, deadline)
        try:
            _await_personal_readers(lane, launch, before.get("writer_instance_id"), min(deadline-3,time.monotonic()+35))
            return _confirm_personal_status(lane, before, deadline)
        except RecoveryFault as error:
            # Preserve the restriction when readiness cannot be confirmed.
            # Never copy an earlier positive observation across a writer change.
            if error.code != "RECOVERY_SCOPE_BLOCKED":
                for key, value in personal_recovery_scope(before).items():
                    if key not in ("recovery_proof", "personal_review_ready", "order_isolation", "active_stop"):
                        error.context.setdefault(key, value)
            raise


def _check_reader_error(report, launch_id):
    reason = report.get("reader_error")
    if reason:
        code, message = {
            "RECOVERY_STOPPED_DURING_READER_START": ("RECOVERY_STOP_REMAINS_ACTIVE","行情进程启动期间触发了停止保护。 / STOP during market reader startup."),
            "RECOVERY_STOP_EVIDENCE_UNAVAILABLE": ("RECOVERY_STOP_EVIDENCE_UNAVAILABLE","无法核实行情进程启动期间的停止保护状态。 / Cannot verify STOP during market reader startup."),
            "REVIEWED_READER_CONFIGURATION_CHANGED": ("RECOVERY_READER_CONFIGURATION_CHANGED","已审核的行情配置发生变化。 / Reviewed market reader configuration changed."),
        }.get(str(reason),("RECOVERY_READERS_NOT_READY","行情进程启动失败。 / Market reader startup failed."))
        raise RecoveryFault(code,message,phase="launch",component="reader",launch_id=launch_id)


def _await_personal_readers(lane, launch, writer, deadline):
    """Service READY alone cannot prove the original market readers started."""
    pid, launch_id, expected = launch
    if expected is None:
        expected = inspect_components(lane, document(lane/"service.json"), timeout=_recovery_budget(deadline,45))
    while type(pid) is int and pid > 0 and isinstance(launch_id,str) and launch_id:
        observed = _report_for(lane, pid)
        if not observed or observed[0]["launch_id"] != launch_id:
            break
        report = observed[0]
        _check_reader_error(report, launch_id)
        rows = report.get("components")
        if (report.get("state") not in ("STARTING","BLOCKED","READY")
                or not isinstance(rows,dict) or not set(rows) <= expected
                or any(not isinstance(row,dict) or row.get("status")=="FAILED"
                       or row.get("process_state") in ("EXITED","COMPLETED") for row in rows.values())):
            break
        if writer is not None and (not isinstance(writer,str) or not writer or rows.get("service",{}).get("writer_instance_id") != writer):
            break
        if _supervisor_report_phase(report,pid,expected,launch_id)=="READY":
            if writer:
                return
            # Older status replies lacked the writer. Require the independent
            # service readiness file to match this launch's service exactly.
            try:
                ready = document(lane/"service-ready.json")
            except (OSError,ValueError):
                break
            if (ready.get("status")=="READY" and ready.get("pid") and ready.get("writer_instance_id")
                    and all(ready[k]==rows["service"].get(k) for k in ("pid","writer_instance_id"))):
                return
            break
        if report.get("state")=="READY" or time.monotonic() >= deadline:
            break
        time.sleep(_recovery_budget(deadline,.25))
    raise RecoveryFault(
        "RECOVERY_READERS_NOT_READY",
        "账户恢复已确认，尚未核实全部服务和行情进程就绪。请先核对行情恢复状态。本次未提交或重发订单。 / "
        "Account recovery acknowledged. Full service and market reader readiness is unconfirmed. "
        "Check market data recovery before trading. No order was submitted or replayed.",
        phase="launch",component="reader",retryable=True,launch_id=launch_id,
    )


def _resume_personal_locked(lane, deadline):
    service = document(lane/"service.json")
    domain = service["domain"]["risk_domain"]
    sync_limit = min(deadline-3,time.monotonic()+30)
    timeout = _recovery_budget(sync_limit,3)
    try:
        state = native("myrmeon-control","--config",str(lane/"control.json"),"--action","status",timeout=timeout)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        raise RecoveryFault(
            "RECOVERY_CONTROL_UNAVAILABLE", "原账户服务尚未通过状态查询确认。本次恢复未提交新订单。请稍后重试并核对原账户状态。 / The original account status could not be confirmed. No new order was submitted. Retry and check the original account.",
            phase="account", component="service", retryable=True, submitted=False,
        ) from error
    if (state.get("send_control") == "AUTHORIZED" and not state.get("stopped")
            and not state.get("gateway_stopped") and personal_review_ready(state)):
        return state
    epoch = state.get("restore_epoch",0)
    key = "resume-" + sha256(f"{domain}:{epoch}".encode()).hexdigest()[:24]
    while True:
        timeout = _recovery_budget(sync_limit,45)
        try:
            result = personal_control(lane,"RESUME_ACCOUNT",key,epoch=epoch,risk_domain=domain,timeout=timeout)
        except (TimeoutError,subprocess.TimeoutExpired,ValueError) as exc:
            if isinstance(exc,ValueError) and control_query_fault(exc).code!="CONTROL_QUERY_TIMEOUT":
                raise
            # The write may have committed. Do not issue another RESUME.
            _confirm_personal_status(lane,state,deadline)
            return state
        reason = result.get("state")
        if reason=="READY":
            return state
        if reason=="WAITING_FOR_ACCOUNT_AND_JOURNAL" and time.monotonic()+.4<sync_limit:
            time.sleep(.4)
            continue
        if reason=="WAITING_FOR_ACCOUNT_AND_JOURNAL":
            raise RecoveryFault(
                "RECOVERY_SYNC_TIMEOUT", "等待账户与账本同步超时。本次恢复未提交新订单。可稍后重试，不会重发原订单。 / Timed out waiting for account and ledger sync. Retry later; no new or old order was sent.",
                phase="account", component="service", retryable=True, submitted=False,
                detail={"reason": reason, **personal_recovery_scope(state)},
            )
        label = _RECOVERY_REASON_TEXT.get(reason, "账户未恢复，请核对停止状态和绑定")
        code = {
            "STOP_REMAINS_ACTIVE":"RECOVERY_STOP_REMAINS_ACTIVE",
            "VENUE_RECONCILIATION_REQUIRED":"RECOVERY_VENUE_EVIDENCE_REQUIRED",
            "OPEN_RESPONSIBILITIES":"RECOVERY_RESPONSIBILITIES_OPEN",
            "STOP_CHANGED":"RECOVERY_STOP_CHANGED",
            "STOP_EVIDENCE_UNAVAILABLE":"RECOVERY_STOP_EVIDENCE_UNAVAILABLE",
            "RECOVERY_SCOPE_BLOCKED":"RECOVERY_SCOPE_BLOCKED",
        }.get(reason,"RECOVERY_ACCOUNT_NOT_READY")
        order_review = {}
        missing, conflicts = (_recovery_evidence(
                       lane, state.get("restore_epoch"), state.get("writer_instance_id"), order_review=order_review)
                   if reason == "VENUE_RECONCILIATION_REQUIRED" else ([], []))
        if conflicts:
            label += "。" + "、".join(_RECOVERY_CONFLICTS[tag][0] for tag in conflicts)
        conflict_text = "".join(_RECOVERY_CONFLICTS[tag][1] + ". " for tag in conflicts)
        missing_text = ""
        if missing:
            names = {"VENUE_TAPE": "场所成交/终态导出", "TERMINAL_WITNESS": "场所终态证据",
                     "ACCOUNT_WITNESS": "账户余额/持仓快照",
                     "NATIVE_QUERY_FAILED": "原生只读查询失败",
                     "EXTERNAL_ACCOUNT_WITNESS_REQUIRED": "账户历史余额、持仓和结算记录",
                     "ORDER_REVIEW_REQUIRED": "历史订单核对结果",
                     "WALLET_FILL_HISTORY_UNVERIFIED": "钱包成交记录",
                     "WALLET_OPEN_INVENTORY_UNVERIFIED": "钱包挂单记录",
                     "USD_M_HISTORY_UNVERIFIED": "合约账户历史记录",
                     "LOCAL_CLIENT_INVENTORY_UNVERIFIED": "交易所订单归属记录"}
            missing_text = " 缺少：" + "、".join(names.get(name, name) for name in missing) + "。"
        if order_review:
            pending = order_review.get("unknown_count", 0) + order_review.get("conflict_count", 0)
            label += f"。历史订单待核对（{pending} 笔）" if pending else "。历史订单待核对"
            conflict_text += f"Historical orders pending review ({pending}). " if pending else "Historical orders pending review. "
        raise RecoveryFault(
            code, f"{label}。{missing_text}本次恢复未提交新订单，也不会自动重发原订单。 / {conflict_text}Account recovery did not become ready. No new order was submitted and no old order was replayed.",
            phase="account", component="service", retryable=False, submitted=False,
            detail={"reason": reason if isinstance(reason,str) else None, "missing_evidence": missing,
                    "recovery_conflicts": conflicts, "order_review": order_review, **personal_recovery_scope(state)},
        )


def personal_control(lane, operation, request_id, *, timeout=45, language="en", **fields):
    with TemporaryDirectory(dir=lane) as tmp:
        path = Path(tmp) / "personal.json"
        write(path, dict(operation=operation, request_id=request_id, **fields))
        result = native("myrmeon-control", "--config", str(lane/"control.json"),
                        "--action", "personal-order", "--request", str(path), timeout=timeout)
    if operation == "PREVIEW" and result.get("status") == "REJECTED" and result.get("request_id", request_id) == request_id:
        reason = result.get("reason")
        if reason == "MARKET_FEE_EXCEEDS_ACCOUNT_POLICY":
            raise ValueError("订单未提交 · 该市场的费率参数超出本机账户配置上限。" if language == "zh" else
                             "Order not submitted · This market’s fee rate exceeds the local account limit.")
        if isinstance(reason, str) and re.fullmatch(r"[A-Z][A-Z0-9_]{1,95}", reason):
            raise ValueError(("订单未提交 · " if language == "zh" else "Order not submitted · ") + reason)
    if operation == "PREPARE_MARKET":
        if (result.get("request_id") != request_id
                or result.get("status") not in ("MARKET_CHECKING", "MARKET_JOURNAL", "MARKET_SUBSCRIBED")):
            raise ValueError("Market preparation response unavailable or mismatched. Review the market again.")
        return result
    if operation=="SUBMIT" and result.get("status")=="AWAITING_JOURNAL" and result.get("request_id")==request_id:
        return result
    if result.get("status") != "OK" or result.get("request_id") != request_id:
        raise ValueError("Personal order response unavailable or mismatched. Check original request.")
    return result


def personal_wait_policy(intent):
    if "wait_policy" not in intent:
        return "NO_WAIT"
    order = intent.get("order", {})
    if (intent["wait_policy"] != "UNTIL_DEADLINE"
            or (order.get("order_type"), order.get("time_in_force")) not in (("GTC", None), ("LIMIT", "GTC"))):
        raise ValueError("只有 GTC 限价单可选择等待。 / Only resting GTC orders can wait.")
    return "UNTIL_DEADLINE"


def personal_terms(intent, domain, expiry, generation):
    validated_ticket_settings(intent)
    check_personal_payment_cap(intent)
    def amount(raw):
        number = decimal_cash(raw)
        return format(number.normalize(), "f")
    token = intent["execution_id"]
    if not isinstance(token, str) or not re.fullmatch(r"[A-Za-z0-9_.-]{1,96}", token):
        raise ValueError("Expected a stable request ID")
    if type(generation) is not int or generation < 1:
        raise ValueError("Account authorization generation unavailable")
    market = intent.get("execution")
    data = intent["order"]
    budget = "total_pusd" in data
    order = {k:domain[k] for k in ("venue","product","instrument")}
    order.update(side=data["side"], order_type=data["order_type"],
                 quantity_kind="TOTAL_PUSD" if budget else "BASE" if market else "SHARES",
                 quantity=amount(data["total_pusd" if budget else "quantity"]),
                 fee_upper_bps=intent["fee_upper_bps"])
    if "max_order" in intent:
        if decimal_cash(intent["max_order"]) <= 0:
            raise ValueError("Require a positive order cap")
        order["max_order"] = amount(intent["max_order"])
    elif intent.get("inherit_account_limits") is not True:
        raise ValueError("Specify an order cap or inherit the registered account limits")
    if "price" in data:
        order["price"] = amount(data["price"])
    for key in ("reduce_only", "time_in_force"):
        if key in data:
            order[key] = data[key]
    order["market_spec"] = (dict(base=market["base"], quote=market["quote"], fee_upper_bps=intent["fee_upper_bps"])
        if market else {key:intent[key] for key in ("asset_id","market","tick_size","fee_upper_bps")})
    return dict(schema="myrmeon-order-request/2", request_id=token, account_scope=domain["account"],
                book="personal", origin="PERSONAL", authorization_generation=generation, policy_version=1,
                deadline_ns=str(expiry), wait_policy=personal_wait_policy(intent), order=order)


def personal_fingerprint(lane, value):
    h = sha256(json.dumps(value, sort_keys=True, allow_nan=False).encode())
    for name in ("service", "control", "reader", "journal", "supervisor", *account_readers(document(lane/"supervisor.json"))):
        h.update(sha256((lane/(name+".json")).read_bytes()).digest())
    return h.hexdigest()


def trading_permission(root, account, *, enabled=None):
    from myrmeon_mcp_ledger import atomic_write_text, file_lock
    owner = account["account_id"]
    path = root / "live" / f"{owner}.permission.json"
    binding = {key:account.get(key) for key in ("account_id","venue","product","environment","revision")}
    if enabled is None:
        return path.is_file() and document(path) == binding
    path.parent.mkdir(exist_ok=True)
    with file_lock(path.parent/f"{owner}.lock", wait=False) as acquired:
        if not acquired:
            raise ValueError("ACCOUNT_BUSY")
        current = live_account(binding, owner, account["revision"])
        if current.get("live_enabled") or current.get("service_config") or current.get("approved_lane_sha256"):
            raise ValueError("Account already registered. Refresh account status.")
        if enabled:
            atomic_write_text(path, json.dumps(binding))
        else:
            path.unlink(missing_ok=True)
    return enabled


def open_account(args, lane, intent, account, expiry, *, authorized=False):
    """Approve only the observed opening and account policy, with no execution grant."""
    if intent["kind"] == "CONTINUOUS":
        if intent.get("additional_markets") or intent.get("execution",{}).get("inventory"):
            raise ValueError("A personal contract requires a single market without imported inventory")
        request, _ = validated_live_request(intent["strategy"], operator=getattr(args, "personal_desktop", False))
    if intent["kind"] == "CONTINUOUS" and "market" in intent:
        intent = polymarket_fee_basis(intent)
    spec = _manual_market(intent, account)
    svc = spec["service"]
    if intent["kind"] == "CONTINUOUS" and request["execution_scope"] != {
            key: svc["domain"][key] for key in ("venue", "product", "instrument")}:
        raise ValueError("Strategy and opening market differ")
    spec["principal"] = "private-operator"
    svc["execution_authorizations"] = []
    svc.setdefault("execution_risk", {}).update(manual_operator=spec["principal"], account_watch=True)
    if "additional_markets" in intent:
        prepare_desk_routes(spec, intent)
    if svc["domain"]["product"] == "PERP":
        personal_margin_policy(svc["domain"])
    if "auto_restart" in spec:
        policy = spec["auto_restart"]
        policy["components"] = [k for k in policy["components"] if k != "worker"]
        if not policy["components"]:
            del spec["auto_restart"]
    # Drafts with the same observed wallet and reviewed policy share an opening.
    # The order/strategy and deadline still pin the individual review below.
    lane = lane.with_name(_desk_digest(spec)[:24])
    if not lane.exists():
        if args.confirm:
            raise ValueError("Account opening changed or preview missing. Review again.")
        lane.parent.mkdir(exist_ok=True)
        with TemporaryDirectory(dir=lane.parent) as scratch:
            path = Path(scratch)/"spec.json"
            write(path, spec)
            prepare(argparse.Namespace(lane=lane, account=account["account_id"], spec=path,
                    pg_config=args.pg_config or args.config_root/"pg.json", strategy_request=None,
                    manual_operator=True))
    service = document(lane/"service.json")
    if ((lane/"launch.json").exists() or not manual_authority(service)
            or service["domain"]["account"] != account["account_id"]
            or service["venue"]["credential_revision"] != account["revision"]):
        raise ValueError("Account configuration changed or already started. Inspect its registration.")
    inspection = lane_command(argparse.Namespace(command="live-inspect", lane=lane))["lane"]
    pin = ["personal-account/1", inspection["lane_sha256"], args.start, intent]
    review = personal_fingerprint(lane, pin)
    zh = args.language == "zh"
    display = ("仅启用交易账户，不提交订单。启用后请重新预览订单。" if zh else
               "Enable the trading account only. No order submission. Preview the order again after activation.")
    if intent["kind"] == "CONTINUOUS":
        display = ("仅启用交易账户，不分配本金、不启动策略。请在资金页授权本金，再预览合同。" if zh else
                   "Enable the account only. No allocation or trading. Authorize principal in Funding, then review the contract.")
    display += "\n" + wallet_summary(service,("domain","capital","limits","fee_bps","allocations","inventory","perp"),zh)
    display += "\n" + ("风控来源 " if zh else "Risk sources ") + json.dumps(service["account_policy"]["sources"],sort_keys=True)
    result = dict(lane=str(lane), review_sha256=review, strategy="personal-account", summary=display)
    if not authorized:
        if not args.confirm and not args.window:
            return dict(result,status="REVIEW_REQUIRED")
        if args.confirm != review and (args.confirm or not args.window or not local_live_confirm(display,zh)):
            raise ValueError("Account review digest mismatch")
    if account["verification"] != "LIVE_ACCOUNT_READ_VERIFIED":
        if lane_command(argparse.Namespace(command="live-verify",lane=lane)).get("verification") != "LIVE_ACCOUNT_READ_VERIFIED":
            raise ValueError("Account verification incomplete")
    if personal_fingerprint(lane,pin) != review or time.time_ns() >= expiry:
        raise ValueError("Account review expired or changed")
    if hasattr(args,"begin_submission"):
        args.begin_submission()
    ack = lane_command(argparse.Namespace(command="live-authorize",lane=lane,
                       reviewed_sha256=inspection["lane_sha256"],initial_or_same=True))
    if ack.get("approved_lane_sha256") != inspection["lane_sha256"]:
        raise ValueError("Account approval not confirmed")
    if not args.start:
        return dict(result,status="AUTHORIZED_NOT_STARTED")
    started = launch_reviewed(lane,result,{"expires_at_ns":expiry})
    if started["status"] == "SERVICE_AUTHORIZED":
        started["status"] = "PERSONAL_ACCOUNT_ENABLED"
    return started


def personal_market_review(args, lane, terms, intent, digest, expiry):
    """A market subscription cannot authorize a trade, even if the book becomes ready."""
    pin = ["personal-market/1", terms, digest, intent]
    review = personal_fingerprint(lane, pin)
    zh = args.language == "zh"
    order = terms["order"]
    market = {k: order[k] for k in ("venue", "product", "instrument")}
    if "asset_id" in intent:
        market.update(market=intent["market"]["id"], asset_id=intent["asset_id"],
                      outcome=intent["outcome"], tick_size=intent["tick_size"])
    else:
        market.update(base=order["market_spec"]["base"], quote=order["market_spec"]["quote"])
    market["fee_upper_bps"] = order["fee_upper_bps"]
    display = ("仅核验、登记并订阅此市场。不提交订单，也不排队。订阅后须重新审核并确认新订单。"
               if zh else "Verify, register and subscribe to this market only. No order will be submitted or queued. "
                          "Review and confirm a new order after subscription.")
    display += "\n" + terms["account_scope"] + " · " + intent["expires_at"]
    display += "\n" + json.dumps(market, ensure_ascii=True, sort_keys=True)
    result = dict(lane=str(lane), strategy="personal-market", market_only=True, review_sha256=review, summary=display)
    if not args.confirm and not args.window:
        return dict(result, status="REVIEW_REQUIRED")
    if args.confirm != review and (args.confirm or not args.window or not local_live_confirm(display, zh)):
        raise ValueError("Market preparation review digest mismatch")
    if time.time_ns() >= expiry or personal_fingerprint(lane, pin) != review:
        raise ValueError("Market preparation expired or changed")
    if hasattr(args, "begin_market_preparation"):
        args.begin_market_preparation()
    status = _prepare_ticket_market(lane, terms, digest, expiry)
    return dict(result, status=status, request_id=terms["request_id"])


def _prepare_ticket_market(lane, terms, digest, expiry):
    """Registration only. Neither this step nor its digest can submit an order."""
    token = terms["request_id"]
    deadline = time.monotonic() + 30
    status = "MARKET_PENDING"
    delay = .25
    while True:
        remaining = min(3, deadline - time.monotonic(), (expiry - time.time_ns()) / 1e9)
        if remaining <= 0:
            break
        try:
            reply = personal_control(lane, "PREPARE_MARKET", token, terms=terms,
                                     review_sha256=digest, timeout=remaining)
        except (OSError, subprocess.TimeoutExpired, json.JSONDecodeError):
            break
        except ValueError as exc:
            if control_query_fault(exc).code != "CONTROL_QUERY_TIMEOUT":
                raise
            break
        status = reply["status"]
        if status == "MARKET_SUBSCRIBED":
            break
        time.sleep(max(0, min(delay, deadline - time.monotonic(), (expiry - time.time_ns()) / 1e9)))
        delay = min(1, delay * 2)
    return status


def _review_ticket(args, lane, terms, intent, expiry):
    """Resolve one immutable ticket. Only an explicit final order digest reaches SUBMIT."""
    token = terms["request_id"]
    auto = getattr(args, "prepare_ticket_market", False) and not args.confirm and not args.window
    zh = args.language == "zh"
    preparing = prepared = False
    deadline = time.monotonic() + 40
    delay = .25
    while True:
        response = personal_control(lane, "PREVIEW", token, language=args.language, terms=terms)
        digest = response.get("review_sha256")
        if not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise ValueError("Missing service review digest")
        reason = response.get("reason")
        if "market_review_sha256" in response:
            key = response["market_review_sha256"]
            cause = reason == "EXECUTION_BOOK_SOURCE_PENDING" or (
                terms["order"]["product"] == "PREDICTION_CLAIM" and reason == "ACCOUNT_INVENTORY_DEPENDENCIES_UNKNOWN")
            if (response.get("allowed") is not False or response.get("verdict") not in ("BLOCKED", "WAITABLE")
                    or not cause or not isinstance(key, str) or not re.fullmatch(r"[0-9a-f]{64}", key)
                    or key == digest):
                raise ValueError("Invalid market preparation review")
            if not auto:
                if terms["wait_policy"] != "NO_WAIT" and response["verdict"] == "WAITABLE":
                    return response, None
                return response, personal_market_review(args, lane, terms, intent, key, expiry)
            preparing = True
            if not prepared:
                # A reader can come online while the registration is being
                # journaled. Re-preview before asking to advance another step.
                reply = personal_control(lane, "PREPARE_MARKET", token, terms=terms,
                                         review_sha256=key, timeout=5)
                prepared = reply["status"] == "MARKET_SUBSCRIBED"
        elif not (preparing and response.get("allowed") is False and reason in (
                "EXECUTION_BOOK_SOURCE_PENDING", "ACCOUNT_INVENTORY_DEPENDENCIES_UNKNOWN",
                "EXECUTION_BOOK_SESSION_PENDING", "EXECUTION_BOOK_CUT_PENDING",
                "EXECUTION_BOOK_BASIS_PENDING", "EXECUTION_BOOK_INCOMPLETE", "ACCOUNT_RESOURCE_UNOBSERVED",
                "EXECUTION_BOOK_PENDING", "EXECUTION_BOOK_STALE", "ACCOUNT_SYNC_UNVERIFIED",
                "AWAITING_JOURNAL", "AWAITING_ACCOUNT_READY", "AWAITING_ACCOUNT_SYNC")):
            return response, None
        # Wait only for the newly subscribed book and current account snapshot.
        # Never retry a submission, a business rejection or a historical audit.
        if time.monotonic() + delay >= deadline or time.time_ns() + int(delay * 1e9) >= expiry:
            raise ValueError("行情或余额仍未就绪，订单未提交。请稍后重新预览。" if zh else
                             "Market or balance not ready. No order submitted. Review again later.")
        time.sleep(delay)
        delay = min(1, delay * 2)


def registered_lane(root, account):
    lane, service = _registered_service(root, account)
    if lane is not None:
        require_current_service(service)
    return lane


def _registered_service(root, account):
    configured = account.get("service_config")
    if configured is None:
        if account.get("live_enabled") or account.get("approved_lane_sha256"):
            raise ValueError(REINITIALIZE_REQUIRED)
        return None, None
    if not isinstance(configured, str) or not configured:
        raise ValueError("ACCOUNT_SERVICE_RECORD_UNREADABLE")
    path = Path(configured)
    try:
        if not path.is_absolute() or path.name != "service.json" or path.resolve(strict=True) != path:
            raise ValueError("ACCOUNT_SERVICE_RECORD_UNREADABLE")
        if (path.parent.parent != root / "live" / ("owner-" + account["account_id"])
                or not re.fullmatch("[0-9a-f]{24}", path.parent.name)):
            raise ValueError("ACCOUNT_SERVICE_RECORD_PATH_DIFFERS")
    except OSError as error:
        raise ValueError("ACCOUNT_SERVICE_RECORD_UNREADABLE") from error
    registered = account.get("registered_revision")
    if type(registered) is not int or registered != account.get("revision"):
        raise ValueError("ACCOUNT_SERVICE_RECORD_REVISION_DIFFERS")
    service = document(path)
    domain = service.get("domain", {})
    if any(domain.get(k) != account.get(k) for k in ("venue", "product")):
        raise ValueError("ACCOUNT_SERVICE_RECORD_BINDING_DIFFERS")
    digest = _desk_digest(service)
    if (digest != account.get("registered_lane_sha256") or digest != account.get("approved_lane_sha256")
            or not domain.get("risk_domain") or domain["risk_domain"] != account.get("registered_risk_domain")
            or domain.get("account") != account["account_id"]
            or service.get("venue", {}).get("credential_revision") != registered):
        raise ValueError("ACCOUNT_SERVICE_RECORD_BINDING_DIFFERS")
    return path.parent, service


def local_database_issue(root, account):
    try:
        lane, service = _registered_service(root, account)
        if lane is not None and service.get("mode") == "LIVE" and account.get("live_enabled") is True:
            _recovery_database(lane, deadline=time.monotonic() + .2, local_only=True)
    except RecoveryFault as error:
        if error.code in {"RECOVERY_DB_UNREACHABLE", "RECOVERY_DB_CONFIG_MISMATCH",
                          "RECOVERY_DB_CONFIG_INVALID", "RECOVERY_CONFIG_UNREADABLE"}:
            return error.code
    except (ValueError, OSError, TypeError, KeyError, AttributeError, OverflowError):
        pass
    return None


def desktop_contract(args, root, proposal, intent, account, expiry, *, ticket_pin=None):
    """New owners and strategy changes require exclusive ownership throughout."""
    single = intent["kind"] == "SINGLE_EXECUTION"
    if single:
        validated_ticket_settings(intent)
        check_personal_payment_cap(intent)
        personal_wait_policy(intent)
    if not account["live_enabled"]:
        if "inherit_account_limits" in intent:
            raise ValueError("Only an existing registered account can supply inherited limits")
        if account.get("service_config") or account.get("approved_lane_sha256"):
            raise ValueError("Review the disabled account registration before activation")
        authorized = (getattr(args,"personal_desktop",False) and args.start and not args.confirm
                      and not args.window and args.account == account["account_id"] and trading_permission(root, account))
        if not authorized:
            return open_account(args, proposal, intent, account, expiry)
        opened = open_account(args, proposal, intent, account, expiry, authorized=True)
        if opened.get("status") != "PERSONAL_ACCOUNT_ENABLED":
            raise ValueError("Check the account startup status before continuing.")
        account = live_account({k:account[k] for k in ("venue","product")}, args.account, account["revision"])

    lane = registered_lane(root, account)
    if getattr(args, "reviewed_strategy", None) == "personal-account" and not args.reviewed_book:
        raise ValueError("Review purpose changed. Start a new review")
    if not args.start:
        raise ValueError("Review the original registered account workspace")
    if not single:
        return additional_contract(args, lane, intent, account, expiry)
    svc = document(lane/"service.json")
    if not manual_authority(svc):
        try:
            static_operator_grant(svc)
        except ValueError as exc:
            raise ValueError(REINITIALIZE_REQUIRED) from exc
        raise ValueError(SINGLE_ACCOUNT_REQUIRED)
    if _desk_digest(svc) != account["approved_lane_sha256"]:
        raise ValueError("Registered account changed")
    if account["venue"] == "binance":
        intent = with_fee_basis(intent, svc["fee_bps"])
    return single_execution(args, lane, svc, intent, account, expiry, ticket_pin=ticket_pin)


def _validated_ticket_market(intent, account, service, expiry):
    """Apply registered constraints for validation only. Do not copy them into order terms."""
    if "inherit_account_limits" not in intent:
        spec, _ = connection_plan(intent, account, expiry, reuse=True)
        settings = intent.get("ticket_settings", {})
        # Settings can establish account policy on first activation only.
        for key, value in settings.items():
            saved = service["limits"].get(key)
            if type(value) != type(saved) or value != saved:
                raise ValueError(f"Ticket setting differs from the registered account: {key}")
        return spec
    if intent["inherit_account_limits"] is not True or {"ticket_settings", "capital", "max_position_notional"} & intent.keys():
        raise ValueError("Choose registered account limits or explicit opening terms")
    check_personal_payment_cap(intent)
    limits = service["limits"]
    caps = [limits["max_order_notional"], limits["max_in_flight_notional"]]
    if "max_order" in intent:
        caps.append(intent["max_order"])
    validation = dict(intent, max_order=min(caps, key=decimal_cash),
                      ticket_settings={"min_order_notional": limits["min_order_notional"]})
    if "execution" in intent:
        validation["max_position_notional"] = limits["max_position_notional"]
        return _binance_market(validation, account, True)
    return _prediction_market(validation, account, True)


def _registered_ticket(args, root, proposal, intent, account, expiry):
    """Serialize one request ID, never a different order's control round trips."""
    from myrmeon_mcp_ledger import file_lock
    token = intent["execution_id"]
    if not isinstance(token, str) or not re.fullmatch(r"[A-Za-z0-9_.-]{1,96}", token):
        raise ValueError("Expected a stable request ID")
    account = dict(account)
    lane = registered_lane(root, account)
    key = sha256(token.encode()).hexdigest()
    lock = lane.parent / ("request-" + key + ".lock")
    with file_lock(lock, wait=False) as acquired:
        if not acquired:
            raise ValueError("REQUEST_BUSY: Check the original request. Do not resubmit it.")
        with _owner_recovery_lock(lane, ticket=True):
            if registered_lane(root, account) != lane:
                raise ValueError("Registered account changed")
            ticket_pin = (root, lane, personal_fingerprint(lane, ["registered-ticket/1", token]))
        if getattr(args, "release_ticket_guard", None):
            args.release_ticket_guard()
        return desktop_contract(args, root, proposal, intent, account, expiry, ticket_pin=ticket_pin)


def _ticket_terms_digest(terms):
    return sha256(json.dumps(terms, sort_keys=True, allow_nan=False).encode()).hexdigest()


def _existing_ticket(root, account_id, token, marker):
    """Read older desktop attempts without modifying the original receipts."""
    if marker.exists():
        return document(marker).get("terms_sha256") or "unverified"
    folder = root / "manual-contracts"
    for attempt in folder.glob("*.submitted.json"):
        identity = attempt.name.partition(".")[0]
        if not re.fullmatch("[a-f0-9]{32}", identity):
            continue
        try:
            record = document(folder / (identity + ".review.json"))
            terms = (record.get("personal") or {}).get("terms", {})
            if terms.get("account_scope") == account_id and terms.get("request_id") == token:
                return _ticket_terms_digest(terms)
        except (AttributeError, ValueError, OSError):
            # Never attribute an unidentifiable receipt to an unrelated order.
            continue
    return None


def _claim_registered_ticket(args, account, lane, ticket_pin, state, pin, review, expiry):
    """Revalidate identity and authorization after PREVIEW, without locking over RPC."""
    root, original, fingerprint = ticket_pin
    token = pin[1]["request_id"]
    attempt = original.parent / ("attempt-" + sha256(token.encode()).hexdigest() + ".json")
    terms_digest = _ticket_terms_digest(pin[1])
    prior = _existing_ticket(root, account["account_id"], token, attempt)
    if prior is not None:
        if prior != terms_digest:
            raise ValueError("DuplicateConflict: request ID is already bound to other terms")
        raise ValueError("Already submitted. Inspect its existing receipt. Do not send again")
    fresh = live_account(account, account["account_id"], account["revision"])
    latest = native("myrmeon-control", "--config", str(lane / "control.json"), "--action", "status")
    with _owner_recovery_lock(original, ticket=True):
        if (lane != original or fresh.get("live_enabled") is not True or registered_lane(root, fresh) != lane
                or any(fresh.get(k) != account.get(k) for k in (
                    "account_id", "revision", "registered_risk_domain", "approved_lane_sha256"))
                or personal_fingerprint(lane, ["registered-ticket/1", token]) != fingerprint
                or personal_fingerprint(lane, pin) != review or time.time_ns() >= expiry):
            raise ValueError("Personal order expired or registered account changed")
        if (not personal_review_ready(latest) or latest.get("stopped") or latest.get("gateway_stopped")
                or ("gateway_auth_generation" in latest
                    and latest.get("gateway_auth_generation") != latest.get("auth_generation"))
                or latest.get("send_control") != "AUTHORIZED"
                or any(type(latest.get(k)) is not type(state.get(k)) or latest.get(k) != state.get(k) for k in (
                    "writer_instance_id", "writer_epoch", "restore_epoch", "mode", "scope", "risk_domain",
                    "account_id", "boot_namespace", "auth_generation", "gateway_auth_generation", "recovery_basis"))):
            raise ValueError("Service or trading authorization changed. Check the original request.")
        # Persist the inspectable receipt first. Even an interruption before
        # the per-ID index is written is covered by the legacy receipt check.
        args.begin_submission()
        try:
            write(attempt, {"review_sha256": review, "terms_sha256": terms_digest})
        except FileExistsError as error:
            raise ValueError("Already submitted. Inspect its existing receipt. Do not send again") from error


def single_execution(args, lane, service, intent, account, expiry, *, ticket_pin=None):
    """Consume one immutable execution ID through the existing durable request journal."""
    spec = _validated_ticket_market(intent, account, service, expiry)
    scope = spec["service"]["domain"]
    if any(scope[k] != service["domain"][k] for k in ("venue","product","account")):
        raise ValueError("Personal account scope mismatch")
    try:
        state = native("myrmeon-control","--config",str(lane/"control.json"),"--action","status")
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        raise control_query_fault(exc) from exc
    if state.get("stopped") or state.get("gateway_stopped") or not personal_review_ready(state) or state.get("send_control")!="AUTHORIZED":
        raise ValueError("账户尚未就绪，未提交。请核对交易账户栏的状态，仅在显示「连接 / 恢复账户」时使用该操作。"
                         " Account not ready. No order submitted. Check the trading account bar and use Connect / restore account only when available.")
    terms = personal_terms(intent,scope,expiry,state["auth_generation"])
    token = terms["request_id"]
    response, market_review = _review_ticket(args, lane, terms, intent, expiry)
    if market_review is not None:
        return market_review
    digest = response["review_sha256"]
    pin = ["personal-order/1",terms,digest,intent]
    review = personal_fingerprint(lane,pin)
    zh = args.language == "zh"
    waiting = terms["wait_policy"] == "UNTIL_DEADLINE"
    if waiting:
        display = ("确认个人实盘订单，允许等待并自动提交至 " if zh else "Allow automatic submission when ready until ")
    else:
        display = ("确认个人实盘订单，未就绪时不排队。截止 " if zh else "Submit only when ready. No queue. Expires ")
    display += intent["expires_at"]
    if getattr(args, "prepare_ticket_market", False):
        order = terms["order"]
        side = ({"BUY":"买入","SELL":"卖出"}.get(order["side"]) if zh else None) or order["side"]
        display += "\n" + " · ".join(str(x) for x in (account["account_id"], order["venue"], order["product"],
            intent.get("outcome"), side, order["order_type"], order.get("time_in_force")) if x)
        unit = {"SHARES":"份", "BASE":"单位", "TOTAL_PUSD":"pUSD"}.get(order["quantity_kind"]) if zh else None
        display += "\n" + order["quantity"] + " " + (unit or order["quantity_kind"])
        if "price" in order:
            display += " @ " + order["price"]
        if order.get("reduce_only"):
            display += " · " + ("只减仓" if zh else "Reduce only")
        display += "\n" + order["instrument"]
        if "asset_id" in intent:
            display += "\n" + ("市场 " if zh else "Market ") + str(intent["market"]["id"])
            display += " · Token " + str(intent["asset_id"]) + " · Tick " + str(intent["tick_size"])
        if "max_order" in order:
            display += "\n" + ("单笔上限 " if zh else "Order cap ") + order["max_order"]
        display += " · " + ("费率上限 " if zh else "Fee cap ") + str(order["fee_upper_bps"]) + " bps"
    else:
        display += "\n" + account["account_id"] + " · " + token + " · " + json.dumps(intent.get("outcome",""),ensure_ascii=True)
        if "asset_id" in intent:
            display += "\n" + json.dumps(dict(market=intent["market"]["id"],asset_id=intent["asset_id"],tick_size=intent["tick_size"]))
        display += "\n" + json.dumps({k:v for k,v in terms["order"].items() if k!="market_spec"},ensure_ascii=True)
    if "max_order" not in terms["order"]:
        display += "\n" + ("沿用账户限额，本单无额外金额上限。" if zh else "Account limits apply. No additional ticket cap.")
    display += "\n" + ("当前账户政策 " if zh else "Active account policy ") + wallet_summary(service,("capital","limits","perp"),zh)
    if "budget" in response and "reserve" in response and "fee" in response:
        quote = response.get("quote", "")
        market_buy = (terms["order"]["product"] == "SPOT" and terms["order"]["side"] == "BUY"
                      and terms["order"]["order_type"] == "MARKET")
        names = ("本单最高支付" if market_buy else "订单金额", "预计计价币手续费", "预计合计预留", "手动可用") if zh else (
            "Payment cap" if market_buy else "Order value", "Estimated quote fee", "Estimated total hold", "Manual available")
        for label, key in zip(names, ("budget", "fee", "reserve", "available")):
            if response.get(key) is not None:
                display += f"\n{label} {response[key]} {quote}"
    verdict = response.get("verdict")
    if not ((verdict == "READY" and response.get("allowed") is True)
            or (waiting and verdict == "WAITABLE" and response.get("allowed") is False
                and response.get("reason"))):
        reason = str(response.get("reason") or verdict or "UNKNOWN")
        raise ValueError(personal_shortfall(response, zh) or (("订单未提交 · " if zh else "Order not submitted · ") + reason))
    if getattr(args, "prepare_ticket_market", False):
        display += "\n" + (("已就绪，尚未提交" if zh else "Ready for confirmation") if verdict == "READY"
                          else ("等待条件 · " if zh else "Waiting for ") + str(response.get("reason")))
    else:
        display += "\n" + verdict
        display += "\n" + json.dumps({k:response[k] for k in ("request","reason","budget","reserve","fee","summary") if k in response},ensure_ascii=True)
    result = dict(lane=str(lane),review_sha256=review,strategy="personal-order",summary=display,
                  personal=dict(terms=terms,digest=digest),execution_id=token)
    if not args.confirm and not args.window:
        return dict(result,status="REVIEW_REQUIRED")
    if args.confirm != review and (args.confirm or not args.window or not local_live_confirm(display, zh)):
        raise ValueError("Personal order review digest mismatch")
    if time.time_ns() >= expiry or personal_fingerprint(lane,pin) != review:
        raise ValueError("Personal order expired or changed")
    if ticket_pin is not None:
        _claim_registered_ticket(args, account, lane, ticket_pin, state, pin, review, expiry)
    elif hasattr(args,"begin_submission"):
        args.begin_submission()
    receipt = personal_control(lane,"SUBMIT",token,terms=terms,review_sha256=digest)
    pending = any(receipt.get(field)=="AWAITING_JOURNAL" for field in ("state","request","status"))
    return dict(result,status="AWAITING_JOURNAL" if pending else "PERSONAL_ORDER_RECEIVED",receipt=receipt)



def polymarket_fee_basis(intent):
    sys.path.insert(0, str(PROGRAM / "mcp"))
    from myrmeon_mcp_polymarket import GAMMA, market_fee_bps, read_public
    mid = intent["market"]["id"]
    if not isinstance(mid, str) or not re.fullmatch(r"[0-9]{1,24}", mid):
        raise ValueError("Expected a numeric market ID")
    row, _ = read_public(GAMMA, "/markets/" + mid, {})
    fee = market_fee_bps(row)
    if row.get("id") != mid or row.get("conditionId") != intent["market"].get("conditionId") or fee is None:
        raise ValueError("Market fee schedule unavailable")
    return with_fee_basis(intent, fee)


def binance_fee_basis(account, intent):
    execution = intent["execution"]
    symbol = execution["instrument"]
    if (execution["venue"] != "binance" or execution["product"] != account["product"]
            or symbol != execution["base"] + execution["quote"]
            or not re.fullmatch("[A-Z0-9]{2,40}", symbol)):
        raise ValueError("Expected exact Binance product and base/quote symbol")
    row = native("myrmeon-control", "credentials", "fees", account["account_id"], str(account["revision"]), symbol)
    expected = dict(account_id=account["account_id"], credential_revision=account["revision"],
                    venue="binance", product=account["product"], symbol=symbol)
    if (not isinstance(row, dict) or row.get("ok") is not True or type(row.get("credential_revision")) is not int
            or any(row.get(k) != v for k, v in expected.items())):
        raise ValueError("Unexpected Binance fee response")
    return with_fee_basis(intent, row.get("fee_upper_bps"))


def with_fee_basis(intent, fee):
    cap = intent.get("fee_upper_bps", fee)
    if any(type(value) is not int or not 0 <= value <= 10000 for value in (fee, cap)):
        raise ValueError("Expected a fee in integer basis points")
    if fee > cap:
        raise ValueError("市场费率超出合同上限。 / Market fee exceeds the contract limit.")
    return dict(intent, fee_upper_bps=fee)


def connect_live(args):
    root = use_external(args.config_root)
    intent = document(args.input)
    if not getattr(args,"manual_operator",False) and (intent.get("schema") == "myrmeon-manual-contract/1" or intent.get("kind") == "SINGLE_EXECUTION"):
        sys.path.insert(0,str(PROGRAM/"mcp"))
        from myrmeon_proposals import normalize_contract
        intent, embedded = normalize_contract(intent)
        if intent["kind"] != "SINGLE_EXECUTION" or embedded and args.account and args.account != embedded:
            raise ValueError("Select the exact personal order account")
        # CLI and desktop use the same attempt marker and private receipt store.
        # Explicit --start is required even when a prior preview already exists.
        if (args.confirm or args.window) and not args.start:
            raise ValueError("Explicit --start required to activate an account or submit a personal order")
        if args.pg_config and args.pg_config.resolve() != root/"pg.json":
            raise ValueError("Personal orders use the configured desktop Journal")
        import importlib.util
        module = importlib.util.spec_from_file_location("personal_bridge", PROGRAM/"desktop/bridge/operator_live.py")
        bridge = importlib.util.module_from_spec(module)
        module.loader.exec_module(bridge)
        op = bridge.PersonalOperator(root,PROGRAM)
        op.check()
        account_id = args.account or embedded
        folder = op.root/"manual-contracts"
        if args.confirm:
            if not re.fullmatch("[0-9a-f]{64}",args.confirm):
                raise ValueError("Invalid personal review digest")
            identity = document(folder/("cli-"+args.confirm+".json"))["id"]
            if not bridge.IDENTITY.fullmatch(identity):
                raise ValueError("Invalid personal receipt reference")
            prior = document(folder/(identity+".review.json"))
            if account_id!=prior["account"] or intent!=document(folder/(identity+".json")):
                raise ValueError("Personal draft differs from the reviewed terms")
            with _selected_approval():
                return op.confirm(identity, args.confirm)
        result = op.review(intent,account_id,args.language)
        if args.window:
            if not local_live_confirm(result["summary"],args.language=="zh"):
                return dict(status="CANCELLED")
            with _selected_approval():
                return op.confirm(result["id"], result["review_sha256"])
        marker = folder/("cli-"+result["review_sha256"]+".json")
        try:
            write(marker,{"id":result["id"]})
        except FileExistsError:
            result["id"]=document(marker)["id"]
        return result
    common = {"kind", "market", "asset_id", "outcome", "tick_size", "fee_upper_bps", "capital", "max_order", "expires_at"}
    if "execution" in intent and getattr(args,"manual_operator",False):
        common = {"kind","execution","max_position_notional","fee_upper_bps","capital","max_order","expires_at"}
    variants = {"SINGLE_EXECUTION": {"execution_id", "order"}, "CONTINUOUS": {"strategy"}}
    if "inherit_account_limits" in intent:
        if (not getattr(args, "manual_operator", False) or intent["kind"] != "SINGLE_EXECUTION"
                or intent["inherit_account_limits"] is not True or "ticket_settings" in intent):
            raise ValueError("Inheritance requires a single personal ticket on a registered account")
        common -= {"capital", "max_position_notional", "max_order"}
        common.add("inherit_account_limits")
        if "max_order" in intent:
            common.add("max_order")
    if getattr(args, "manual_operator", False) and "wait_policy" in intent:
        variants["SINGLE_EXECUTION"].add("wait_policy")
    if getattr(args, "manual_operator", False) and "ticket_settings" in intent:
        variants["SINGLE_EXECUTION"].add("ticket_settings")
    if getattr(args, "manual_operator", False) and "wind_down" in intent:
        variants["CONTINUOUS"].add("wind_down")
    if getattr(args, "personal_desktop", False) and "restart_policy_v1" in intent:
        if intent["restart_policy_v1"] != "RESUME_IF_RUNNING":
            raise ValueError("Invalid restart permission")
        variants["CONTINUOUS"].add("restart_policy_v1")
    if _cash_strategy(intent):
        common.remove("capital")
        if not getattr(args,"manual_operator",False):
            raise ValueError("Review cash strategies on the private desktop")
        if getattr(args,"personal_desktop",False):
            _cash_terms(intent)
            if "position_transfer" in intent:
                _position_transfer_terms(intent["position_transfer"])
                variants["CONTINUOUS"].add("position_transfer")
        else:
            # A sealed operator has no private Funding access. Its initial static grant
            # must carry an independently reviewed opening budget, never inferred.
            common.add("opening_budget")
    if getattr(args,"manual_operator",False) and "additional_markets" in intent:
        common.add("additional_markets")
    if "fee_upper_bps" not in intent and (intent["kind"] == "CONTINUOUS" or getattr(args, "manual_operator", False)):
        common.remove("fee_upper_bps")
    if intent["kind"] not in variants or set(intent) != common | variants[intent["kind"]]:
        raise ValueError("Supply one exact SINGLE_EXECUTION or CONTINUOUS request")
    if intent["kind"] == "CONTINUOUS" and getattr(args,"manual_operator",False):
        request = intent["strategy"]
        verified_python_source(root, request.get("request",request))
    expiry = authorization_expiry_ns(intent["expires_at"])
    if expiry <= time.time_ns():
        raise ValueError("Expired trading request")
    market = {"venue": "polymarket", "product": "PREDICTION_CLAIM"}
    if "execution" in intent:
        market = {"venue":"binance","product":intent["execution"]["product"]}
    resolve = getattr(args, "controlled_desk", None)
    controlled = (resolve(args.account, market) if resolve and getattr(args, "personal_desktop", False)
                  and intent["kind"] == "CONTINUOUS" else None)
    if controlled is None:
        account = live_account(market, args.account)
    else:
        selected_lane, account = controlled
        if (account.get("environment") != "LIVE_CONTROLLED" or account.get("account_id") != args.account
                or any(account.get(k) != v for k, v in market.items())):
            raise ValueError("Controlled desk selection changed")
    owner = account["account_id"]
    if not re.fullmatch(r"[a-z0-9_-]{1,64}", owner):
        raise ValueError("Invalid configured account")
    base = root / "live"
    base.mkdir(parents=True, exist_ok=True)
    # Separate abandoned proposals without ever replacing a live owner.
    proposal = sha256(json.dumps(intent, sort_keys=True, allow_nan=False).encode()).hexdigest()[:24]
    lane = base / ("owner-" + owner) / proposal
    if controlled is None and not account["live_enabled"] and market["venue"] == "binance":
        intent = binance_fee_basis(account, intent)
    if market["venue"] == "polymarket" and intent["kind"] == "SINGLE_EXECUTION" and "fee_upper_bps" not in intent:
        intent = polymarket_fee_basis(intent)
    sys.path.insert(0, str(PROGRAM / "mcp"))
    from myrmeon_mcp_ledger import file_lock
    if (intent["kind"] == "SINGLE_EXECUTION" and getattr(args, "personal_desktop", False)
            and account.get("live_enabled") is True and account.get("service_config")
            and (not args.confirm or getattr(args, "reviewed_strategy", None) == "personal-order")
            and not args.window and (not args.confirm or hasattr(args, "begin_submission"))):
        return _registered_ticket(args, root, lane, intent, account, expiry)
    with file_lock(base / f"{owner}.lock", wait=False) as acquired:
        if not acquired:
            raise ValueError("ACCOUNT_BUSY: 账户正在处理另一项操作。 / Another account operation is in progress.")
        if controlled is not None:
            return additional_contract(args, selected_lane, intent, account, expiry)
        if intent["kind"] == "SINGLE_EXECUTION" or (
                getattr(args, "personal_desktop", False) and market["product"] in ("SPOT", "PREDICTION_CLAIM")):
            return desktop_contract(args, root, lane, intent, account, expiry)
        if account["live_enabled"] and getattr(args, "manual_operator", False) and args.start and not (lane/"launch.json").exists():
            return additional_contract(args, registered_lane(root, account), intent, account, expiry)
        if "fee_upper_bps" not in intent:
            svc = document(registered_lane(root, account) / "service.json")
            intent = dict(intent, fee_upper_bps=svc["fee_bps"])
        return connect_locked(args, root, lane, intent, account, expiry)


def connect_locked(args, root, lane, intent, account, expiry):
    if intent["kind"] != "CONTINUOUS":
        raise ValueError(SINGLE_ACCOUNT_REQUIRED)
    record = lane / "connection.json"
    if not lane.exists():
        if args.confirm:
            raise ValueError("No pending review for this account")
        if account["live_enabled"]:
            raise ValueError("Use the existing approved account owner. No new lane created")
        configured_pg = os.getenv("MYRMEON_PG_CONFIG")
        pg = args.pg_config or (Path(configured_pg) if configured_pg else root / "pg.json")
        if not pg.is_file():
            raise ValueError("Missing approved local Journal connection. Configure PostgreSQL once or supply --pg-config")
        private_pg(pg)
        spec, request = connection_plan(intent, account, expiry)
        if getattr(args, "manual_operator", False):
            manual_settings(spec, request, intent.get("wind_down"))
            if "additional_markets" in intent:
                prepare_desk_routes(spec,intent)
            elif getattr(args, "personal_desktop", False) and spec["service"]["domain"]["product"] == "PERP":
                svc = spec["service"]
                svc["domain"].update(margin_policy="FIXED_USDM_BOOKS_V1", spot_instruments=[])
                svc["execution_risk"]["account_watch"] = True
        lane.parent.mkdir(exist_ok=True)
        with TemporaryDirectory(dir=lane.parent) as scratch:
            path = Path(scratch) / "spec.json"
            write(path, spec)
            write(path.parent / spec["worker_request"], request)
            prepare(argparse.Namespace(lane=lane, account=account["account_id"], spec=path, pg_config=pg,
                                       strategy_request=None, manual_operator=getattr(args,"manual_operator",False)))
        write(record, {"review": connection_id(lane, intent, False)})
    if not record.is_file() or document(record)["review"] != connection_id(lane, intent, False):
        raise ValueError("Existing owner or request differs. Preserve the lane and reconcile it before changing contracts")
    binding = connection_id(lane, intent, args.start)
    review = binding
    if args.confirm and args.confirm != review:
        raise ValueError("Review digest mismatch")
    service = document(lane / "service.json")
    worker = document(lane / "worker.json")
    private = service.get("execution_risk", {}).get("manual_operator")
    if bool(private) != bool(getattr(args, "manual_operator", False)):
        raise ValueError("Use the original operator workspace for this contract")
    if service["venue"]["credential_revision"] != account["revision"] or service["domain"]["account"] != account["account_id"]:
        raise ValueError("Account changed. Review the new credential revision")
    summary = lane_command(argparse.Namespace(command="live-inspect", lane=lane))
    inspected = summary["lane"]
    grant, = inspected["strategy_grants"]
    if grant["expires_at_ns"] != expiry or inspected["account_id"] != account["account_id"]:
        raise ValueError("Execution scope mismatch")
    zh = args.language == "zh"
    display = live_review_text(summary, worker, zh) + ticket_risk_summary(service,zh)
    if "additional_markets" in intent:
        display += ("\n登记行情标的（不自动下单）" if zh else "\nRegister feeds only ") + json.dumps(sorted(desk_routes(service)),ensure_ascii=True)
        if service["domain"]["product"]=="PERP":
            display += margin_review(service,zh)
    if private:
        if ("additional_markets" not in intent and service["domain"]["product"] == "PERP"
                and service["domain"].get("margin_policy") == "FIXED_USDM_BOOKS_V1"):
            display += margin_review(service,zh)
        first_action = worker["program"]["rules"][0]["action"]
        if first_action["kind"] == "CUSTOM_STRATEGY":
            language = "Python" if first_action["language"] == "PYTHON" else "Rust"
            if first_action["language"] == "RUST_PROCESS":
                language = "独立 Rust" if zh else "Standalone Rust"
            display += f'\n{language} · {first_action["name"]} v{first_action["version"]} · SHA-256 {first_action["source_sha256"]}'
            if first_action["language"] in ("PYTHON", "RUST_PROCESS"):
                display += "\n" + ("将启动受限的本地策略进程，仅确认你信任的代码。" if zh else "Starts a restricted local strategy process. Confirm only trusted code.")
        else:
            display += "\n" + ("原生规则" if zh else "Native rules")
    if private and intent.get("wind_down"):
        policy = intent["wind_down"]
        display += (f'\n按合同退场 · 最多 {policy["max_attempts"]} 次 · 最短间隔 {policy["interval_ms"]} ms · 超时 {policy["timeout_ms"]} ms'
                    if zh else f'\nContract exit on request · {policy["max_attempts"]} attempts · {policy["interval_ms"]} ms minimum · {policy["timeout_ms"]} ms timeout')
        if policy.get("cancel_opening"):
            display += "\n退场时自动请求撤销可确认的开仓挂单" if zh else "\nRequest cancellation of identified opening orders during exit"
        if policy.get("handoff_protection"):
            display += ("\n平仓并停止会申请撤销已确认的保护单及减仓挂单。撤单后若本机中断，剩余持仓可能失去保护。" if zh else
                        "\nClose and stop requests cancellation of identified protection and reduction orders. A local interruption can leave residual positions unprotected.")
        display += "\n" + ("仅使用已审核的减仓规则，可能有剩余持仓。" if zh else "Only reviewed reduction rules. Residual positions are possible.")
    if "execution" in intent:
        ex = intent["execution"]
        display += f'\nBinance {ex["product"]} · {ex["instrument"]} · {"持仓上限" if zh else "Position cap"} {intent["max_position_notional"]} {ex["quote"]}'
        if ex["product"]=="PERP":
            display += f'\n{"单向持仓 · 初始 / 维持保证金" if zh else "One way · Initial / maintenance margin"} {ex["initial_margin_bps"]} / {ex["maintenance_margin_bps"]} bps'
        if "inventory" in ex:
            display += f'\n{"分配库存 / 成本" if zh else "Inventory / cost"} {ex["inventory"]["qty"]} {ex["base"]} / {ex["inventory"]["cost"]} {ex["quote"]}'

    else:
        market_id, outcome, token = intent["market"]["id"], intent["outcome"], intent["asset_id"]
        if (not re.fullmatch(r"[0-9]{1,30}", market_id) or not re.fullmatch(r"[0-9]{1,80}", token)
                or not outcome.isprintable() or len(outcome) > 128):
            raise ValueError("Invalid market identifiers or unsafe outcome label")
        display += f"\n{market_id} · {outcome} · {token}"
    display += fee_scope_summary(service,zh)
    display += f'\n{"费率上限" if zh else "Fee ceiling"} {intent["fee_upper_bps"]} bps'
    if args.start:
        display += "\n" + ("确认后启动并允许真实下单。" if zh else "Confirm to start and allow real orders.")
    else:
        display += "\n" + ("仅授权，不启动。" if zh else "Authorize only. No startup.")
    result = {"lane": str(lane), "review_sha256": review, "summary": display, "kind": intent["kind"],
              "start": args.start, "expires_at": intent["expires_at"], "principal": document(lane / "control.json")["principal"],
              "strategy": grant["strategy_id"], "program_digest": grant["program_digest"],
              "limits": service["limits"], "fee_upper_bps": intent["fee_upper_bps"]}
    if (lane / "launch.json").exists():
        return dict(result, status="CHECK_EXISTING_LAUNCH", retry="Inspect status and order evidence. Never create a replacement ID.")
    pending = lane / "pending-review.json"
    if not args.confirm and not args.window:
        from myrmeon_mcp_ledger import atomic_write_text
        atomic_write_text(pending, json.dumps({"review": review}))
        return dict(result, status="REVIEW_REQUIRED")
    if args.confirm and (not pending.exists() or document(pending).get("review") != review):
        raise ValueError("No matching pending review. Check authorization and lane status")
    if args.window and not local_live_confirm(display, zh):
        pending.unlink(missing_ok=True)
        return dict(result, status="CANCELLED")
    callback_root = None
    if private and hasattr(args, "callback_profile"):
        action = worker["program"]["rules"][0]["action"]
        if action.get("kind") == "CUSTOM_STRATEGY" and action.get("language") in ("PYTHON", "RUST_PROCESS"):
            callback_root = args.callback_profile(action)
    pending.unlink(missing_ok=True)
    if account["verification"] != "LIVE_ACCOUNT_READ_VERIFIED":
        verified = lane_command(argparse.Namespace(command="live-verify", lane=lane))
        if verified.get("verification") != "LIVE_ACCOUNT_READ_VERIFIED":
            raise ValueError("Live verification incomplete")
    if connection_id(lane, intent, args.start) != binding or time.time_ns() >= expiry:
        raise ValueError("Expired or changed review")
    if hasattr(args,"begin_submission"):
        args.begin_submission()
    approved = lane_command(argparse.Namespace(command="live-authorize", lane=lane,
                            reviewed_sha256=inspected["lane_sha256"], initial_or_same=True))
    if approved.get("approved_lane_sha256") != inspected["lane_sha256"]:
        raise ValueError("Approval not confirmed. Inspect the existing authorization")
    if not args.start:
        return dict(result, status="AUTHORIZED_NOT_STARTED")
    if connection_id(lane, intent, True) != binding or time.time_ns() >= expiry:
        raise ValueError("Authorized but changed or expired. Not started")
    if callback_root:
        return launch_reviewed(lane, result, grant, callback_root=callback_root)
    return launch_reviewed(lane, result, grant)


def resume_owner(lane, *, deadline=None):
    """Reattach to a healthy owner or restart its exact journal. Never re-arm an order."""
    with _owner_recovery_lock(lane):
        _resume_owner_locked(lane, deadline=deadline)


@contextmanager
def _owner_recovery_lock(lane, *, ticket=False):
    from myrmeon_mcp_ledger import file_lock
    # Overlapping independent ticket checks can briefly contend on local
    # files. Never wait here for owner recovery, RPC or an order response.
    for attempt in range(21 if ticket else 1):
        if attempt:
            time.sleep(.01)
        with file_lock(lane.parent.parent/(lane.parent.name[6:]+".lock"), wait=False) as acquired:
            if acquired:
                yield
                return
    raise ValueError("ACCOUNT_BUSY: 账户正在处理另一项操作。 / Another account operation is in progress.")


def _last_service_line(path):
    # Bound both reads. Never forward a log line or a local path to the renderer.
    with path.open("rb") as stream:
        stream.seek(max(0, stream.seek(0, 2) - 8192))
        lines = stream.read(8192).splitlines()
    return lines[-1].decode("utf-8") if lines else ""


def _failed_service_exit(lane, report):
    """Only the supervisor's wait-confirmed terminal exit, never a readiness timeout."""
    rows = report.get("components")
    if not isinstance(rows, dict) or set(rows) != {"journal", "service"}:
        return False
    service, journal = rows["service"], rows["journal"]
    return (report.get("schema") == "myrmeon-lane-status/1" and report.get("state") == "FAILED"
            and report.get("mode") == "LIVE" and bool(report.get("scope"))
            and isinstance(service, dict) and service.get("status") == "FAILED"
            and isinstance(journal, dict) and journal.get("status") == "READY"
            and service.get("detail") == f"invalid input: service exited (exit code: 1); see {lane / 'service.log'}")


def _legacy_failed_service_pid(lane, report):
    # Older supervisors dropped the PID after wait() returned exit code 1.
    # A fault alone is never exit evidence. Cross-check the matching Journal
    # launch and the final failure, then require OS exit checks on ALL PIDs.
    if not _failed_service_exit(lane, report):
        raise ValueError("Missing previous process identity")
    journal = lane / "journal-ready.json"
    journal_pid = report["components"]["journal"].get("pid")
    fault = json.loads(_last_service_line(lane / "service-status.faults.jsonl"))
    if not isinstance(fault, dict):
        raise ValueError("Invalid previous service failure")
    pid = fault.get("pid")
    stamp = fault.get("observed_at_ns")
    written = (lane / "supervisor-report.json").stat().st_mtime_ns
    if not (fault.get("schema") == "myrmeon-fault-observation/1"
            and fault.get("source") == "TRADING_SERVICE" and fault.get("kind") == "PROCESS_FAILURE"
            and fault.get("phase") == "FAILED" and fault.get("mode") == report["mode"]
            and fault.get("scope") == report["scope"] and type(pid) is int and 0 < pid <= 0x7fffffff
            and pid not in (journal_pid, report["pid"]) and document(journal).get("pid") == journal_pid
            and type(stamp) is int and journal.stat().st_mtime_ns <= stamp <= written
            and written - stamp <= 5_000_000_000):
        raise ValueError("Unconfirmed previous service identity")
    return pid


def last_service_failure(lane, report):
    """Diagnostic only. Never admit a recovery based on a log message."""
    if not _failed_service_exit(lane, report):
        return None
    try:
        log = lane / "service.log"
        age = (lane / "supervisor-report.json").stat().st_mtime_ns - log.stat().st_mtime_ns
        if not 0 <= age <= 5_000_000_000:
            return None
        line = _last_service_line(log)
    except (OSError, ValueError):
        return None
    prefix = "trading service failed: invalid input: Polymarket: "
    reason = line.removeprefix(prefix)
    if line.startswith(prefix) and reason in {
            "CLOB_SIGNER_API_KEY_ASSOCIATION_UNVERIFIED", "CLOB_AUTH_REJECTED",
            "CLOB_AUTH_ACCESS_DENIED", "CLOB_AUTH_RATE_LIMITED", "CLOB_SIGNER_KEY_NOT_LISTED",
            "CLOB_AUTH_RESPONSE_UNAVAILABLE", "POLYMARKET_SIGNER_KEY_MISMATCH",
            "POLYMARKET_WALLET_AUTHORITY_UNVERIFIED"}:
        return reason
    return None


def verified_owner_exit(lane):
    """Read-only exit evidence. Recovery checks it again under the owner lock."""
    report = document(lane/"supervisor-report.json")
    if (not isinstance(report.get("launch_id"), str) or not report["launch_id"]
            or not isinstance(report.get("components"), dict) or not (lane/"launch.json").is_file()):
        raise ValueError("Missing original supervisor evidence")
    # Never start a competing supervisor when an old owner may be recovering.
    for name, row in [(None, report), *report["components"].items()]:
        pid = row.get("pid") if isinstance(row, dict) else None
        if name == "service" and isinstance(row, dict) and "pid" not in row:
            pid = _legacy_failed_service_pid(lane, report)
        if type(pid) is not int or not 0 < pid <= 0x7fffffff:
            raise ValueError("Missing previous process identity")
        if os.name=="nt":
            import ctypes
            kernel = ctypes.WinDLL("kernel32",use_last_error=True)
            kernel.OpenProcess.restype=ctypes.c_void_p
            handle=kernel.OpenProcess(0x100000,False,int(pid))
            if handle:
                try:
                    # An exited child can still have a PID while the launcher
                    # owns a handle. Only a signalled process proves exit.
                    if kernel.WaitForSingleObject(ctypes.c_void_p(handle),0) != 0:
                        raise ValueError("Previous process still present. Wait for reconciliation")
                finally:
                    kernel.CloseHandle(ctypes.c_void_p(handle))
                continue
            if ctypes.get_last_error()!=87:
                raise ValueError("Cannot verify previous owner shutdown")
        else:
            try:
                os.kill(int(pid),0)
            except ProcessLookupError:
                continue
            raise ValueError("Previous process still present")
    if document(lane / "supervisor-report.json") != report:
        raise ValueError("Previous supervisor changed during exit verification")
    return report


def _resume_owner_locked(lane, *, personal=False, deadline=None):
    ctl = str(lane/"control.json")
    timeout = _recovery_budget(deadline,3)
    try:
        native("myrmeon-control","--config",ctl,"--action","status",timeout=timeout)
        return
    except (subprocess.TimeoutExpired, TimeoutError, json.JSONDecodeError) as exc:
        raise control_query_fault(exc) from exc
    except ValueError as exc:
        # A native control client may report a socket timeout on stderr.
        # Neither a timed-out status request nor an invalid reply proves exit.
        fault = control_query_fault(exc)
        if fault.code == "CONTROL_QUERY_TIMEOUT":
            raise fault from exc
    report = verified_owner_exit(lane)
    cfg=document(lane/"supervisor.json")
    original = document(lane/"service.json")
    expected = inspect_components(lane, original, timeout=_recovery_budget(deadline,45))
    cfg = recovery_supervisor(lane, cfg, expected)
    # This action recovers the account, not strategy execution. A crashed
    # Worker cannot prove a clean cross-service checkpoint. Keep its
    # original files intact for separate, verified strategy recovery.
    service = document(lane/"service.json")
    if service != original:
        raise ValueError("Original service changed during recovery")
    risk = service.get("execution_risk",{})
    account_only = "worker" not in expected or (
        risk.get("manual_operator") and service.get("recovery") and
        (service["domain"]["product"] != "PERP" or service["domain"].get("spot_instruments")
         or service["domain"].get("margin_policy") == "FIXED_USDM_BOOKS_V1"))
    if account_only:
        expected.discard("worker")
        cfg["components"].pop("worker",None)
        if "auto_restart" in cfg:
            policy=cfg["auto_restart"]
            policy["components"]=[n for n in policy["components"] if n!="worker"]
            if not policy["components"]:
                del cfg["auto_restart"]
        if service["mode"] == "LIVE" and risk.get("manual_operator") and "reader" in expected:
            cfg.setdefault("auto_restart", {"components": ["reader"]})
    validate_supervisor(lane, cfg, expected)
    previous_launch = report["launch_id"]
    launch_id = None
    restart=lane/("resume-"+uuid4().hex+".json")
    write(restart,cfg)
    # Check the exact saved Journal target before starting a new Supervisor.
    # This is a connection check only: Myrmeon has no trusted installation
    # record for managing this PostgreSQL cluster and therefore never starts
    # a database program or a machine-specific script here.
    database = _recovery_database(lane, deadline=deadline)
    _recovery_budget(deadline,100)
    with (lane/"supervisor.log").open("ab") as log:
        proc=subprocess.Popen([binary("myrmeon-supervisor"),"--config",str(restart)],cwd=lane,
            stdin=subprocess.DEVNULL,stdout=log,stderr=log,creationflags=getattr(subprocess,"CREATE_NO_WINDOW",0))
    # Include the native component readiness budgets, with room for
    # the final status call inside the desktop request timeout.
    deadline = min(deadline or float("inf"), time.monotonic()+100)
    while time.monotonic() < deadline:
        report = _report_for(lane, proc.pid)
        if report is not None:
            current, rows = report[0], report[0].get("components")
            rows = rows if isinstance(rows, dict) else {}
            launch_id = pin_launch(current, previous_launch, launch_id)
            if personal:
                _check_reader_error(current, launch_id)
            state = current.get("state")
            if state == "FAILED":
                raise _failed_start(lane, proc.pid, database=database["target"].get("database"))
            phase = _supervisor_report_phase(current, proc.pid, expected, launch_id)
            if phase == "READY":
                return proc.pid, launch_id, expected
            # A recovered personal account deliberately reports its Service
            # as BLOCKED until the owner sends RESUME_ACCOUNT. That is not a
            # failed startup: once this exact Service answers STATUS, return
            # to resume_personal_account so that the explicit recovery step
            # can classify stop, evidence and synchronization state. A
            # different failed/blocked component is still a startup failure.
            blocking = [name for name, row in rows.items()
                        if not isinstance(row, dict) or row.get("status") != "READY"]
            # Native startup stops at a blocked Service before any Reader starts.
            # Only explicit personal recovery may continue from that exact prefix.
            prefix = (personal and manual_authority(service)
                      and set(rows) == {"journal", "service"} and "worker" not in expected)
            if (state == "BLOCKED" and (set(rows) == expected or prefix) and blocking == ["service"]
                    and isinstance(rows["service"], dict) and rows["service"].get("status") == "BLOCKED"
                    and proc.poll() is None):
                timeout = _recovery_budget(deadline,2)
                try:
                    native("myrmeon-control", "--config", str(lane / "control.json"),
                           "--action", "status", timeout=timeout)
                    return proc.pid, launch_id, expected
                except (OSError, ValueError, subprocess.SubprocessError):
                    pass
            elif phase == "BLOCKED":
                fault = _failed_start(lane, proc.pid, database=database["target"].get("database"))
                fault.context["process_alive"] = proc.poll() is None
                raise fault
        if proc.poll() is not None:
            # The Supervisor writes its terminal report durably before exit.
            # Only a report stamped with this exact PID is admissible here.
            raise _failed_start(lane, proc.pid, database=database["target"].get("database"))
        time.sleep(min(.25,max(0,deadline-time.monotonic())))
    raise _start_timeout(lane, proc.pid, proc.poll() is None)


def pin_launch(report, previous_launch, launch_id):
    current = report.get("launch_id")
    if (not isinstance(current, str) or not current or current == previous_launch
            or (launch_id is not None and launch_id != current)):
        raise ValueError("Unexpected Supervisor launch identity")
    return current


def supervisor_phase(lane, pid, *, expected=None, launch_id=None):
    try:
        report = document(lane / "supervisor-report.json")
    except (OSError, ValueError):
        return "WAIT"
    return _supervisor_report_phase(report, pid, expected, launch_id)


def _supervisor_report_phase(report, pid, expected, launch_id):
    if report.get("pid") != pid or not report.get("launch_id"):
        return "WAIT"
    if report.get("state") in ("FAILED", "BLOCKED"):
        return "BLOCKED"
    rows = report.get("components")
    if report.get("state") != "READY" or not isinstance(rows, dict):
        return "WAIT"
    if launch_id is not None and report["launch_id"] != launch_id:
        return "BLOCKED"
    if expected is None:
        expected = {"journal", "reader", "service", "worker"}
    if set(rows) != expected:
        return "WAIT"
    return "READY" if all(isinstance(r, dict) and r.get("status") == "READY" for r in rows.values()) else "BLOCKED"


def launch_components(lane):
    expected = inspect_components(lane, document(lane / "service.json"))
    validate_supervisor(lane, document(lane / "supervisor.json"), expected)
    return expected


def launch_reviewed(lane, result, grant, *, callback_root=None):
    expected = launch_components(lane)
    if (lane / "supervisor-report.json").exists():
        raise ValueError("Unexpected previous launch. Inspect the original service before recovery")
    launch_id = None
    # The durable marker prevents a repeated host invocation from launching a second owner.
    write(lane / "launch.json", {"review": result["review_sha256"], "at_ns": time.time_ns()})
    with (lane / "supervisor.log").open("ab") as log:
        proc = subprocess.Popen([binary("myrmeon-supervisor"), "--config", str(lane / "supervisor.json")],
                                env=({**os.environ, "MYRMEON_OPERATOR_ROOT": str(callback_root)}
                                     if callback_root else None),
                                stdin=subprocess.DEVNULL, stdout=log, stderr=log, cwd=lane,
                                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    config = str(lane / "control.json")
    until = time.monotonic() + 35
    while time.monotonic() < until and time.time_ns() < grant["expires_at_ns"]:
        if proc.poll() is not None:
            return dict(result, status="SUPERVISOR_EXITED_CHECK_LANE")
        report = _report_for(lane, proc.pid)
        if report is not None:
            launch_id = pin_launch(report[0], None, launch_id)
        try:
            state = native("myrmeon-control", "--config", config, "--action", "status", timeout=3)
        except (ValueError, subprocess.TimeoutExpired):
            time.sleep(0.25)
            continue
        if state.get("stopped") is not False or state.get("gateway_stopped") is not False:
            return dict(result, status="STOPPED")
        if state.get("economic_restore_complete") is True and state.get("send_control") == "AUTHORIZED":
            phase = supervisor_phase(lane, proc.pid, expected=expected, launch_id=launch_id) if launch_id else "WAIT"
            if phase == "BLOCKED":
                return dict(result, status="SUPERVISOR_BLOCKED_CHECK_LANE", pid=proc.pid)
            if phase != "READY" or proc.poll() is not None or time.time_ns() >= grant["expires_at_ns"]:
                time.sleep(0.25)
                continue
            return dict(result, status="SERVICE_AUTHORIZED", pid=proc.pid)
        time.sleep(0.25)
    return dict(result, status="CHECK_SERVICE_STATUS", pid=proc.pid)


def contract_status(args):
    """Read one desktop receipt. Never launch, resume or send a control instruction."""
    import importlib.util
    module = importlib.util.spec_from_file_location("receipt_bridge", PROGRAM/"desktop/bridge/operator_live.py")
    bridge = importlib.util.module_from_spec(module)
    module.loader.exec_module(bridge)
    profile = document(Path(os.environ["LOCALAPPDATA"])/"Myrmeon"/"desktop-entry-v1.json")
    if profile.get("schema") != "myrmeon-desktop-entry/1":
        raise ValueError("Invalid desktop profile")
    op = bridge.PersonalOperator(profile["ConfigRoot"], PROGRAM)
    folder = op.root/"manual-contracts"
    identity = args.receipt
    if identity == "latest":
        marker = max(folder.glob("*.submitted.json"), key=lambda p:p.stat().st_mtime_ns, default=None)
        if not marker:
            raise ValueError("No submitted contract")
        identity = marker.name.split(".")[0]
    if not bridge.IDENTITY.fullmatch(identity):
        raise ValueError("Invalid contract ID")
    return read_contract_receipt(op, folder, identity)


def read_contract_receipt(op, folder, identity):
    flow = None
    evidence = ("order_scope", "execution_metrics", "source", "coverage", "journal_stream",
                "durable_prefix", "durable_digest", "financial_revision", "contract_id", "observed_at_ns")
    review = document(folder/(identity+".review.json"))
    try:
        if (review.get("book") or {}).get("activation_sha256"):
            flow = op.manage(dict(id=identity, operation="BOOK_STATUS"))
            if flow["stages"]["activate"]["status"] != "DURABLE":
                return dict(flow, orders_state="UNKNOWN")
        status = op.manage(dict(id=identity, operation="STATUS"))
    except (ValueError, OSError, subprocess.SubprocessError):
        # The current grant may have changed or its service may be offline.
        # HISTORY independently verifies the original receipt, account and
        # contract before reading the Journal. A failed binding stays an error.
        try:
            page = op.manage(dict(id=identity, operation="HISTORY", section="orders", offset="0"))
        except (ValueError, OSError, subprocess.SubprocessError):
            if flow:
                return dict(flow, orders_state="UNKNOWN")
            raise
        if flow is None and (review.get("book") or {}).get("activation_sha256"):
            flow = dict(status="UNKNOWN")
        status = {key: page[key] for key in evidence if key in page}
        status.update(id=identity, orders_state="UNKNOWN", orders=page["data"],
                      truncated=page["next_offset"] is not None, restored=None,
                      continuous=document(folder/(identity+".json"))["kind"]=="CONTINUOUS")
    if status.get("personal"):
        return status
    result = {key:status.get(key) for key in ("id","observed_at_ns","restored","stopped","orders_state",
        "unknown_count","position_count","unsettled","truncated","continuous")}
    if flow:
        result["book_status"] = flow
    result.update({key: status[key] for key in evidence if key in status})
    def order_summary(row):
        summary = {key: row[key] for key in (
            "id", "instrument", "side", "state", "status", "filled_qty", "reason", "remaining_qty",
            "writer_started", "handed_off", "cancel_state", "liability", "reserved_cash",
            "reserved_qty", "reserved_fee", "released", "fees") if key in row}
        # Current operator observations use filled, durable order rows use filled_qty.
        if "filled_qty" not in summary and "filled" in row:
            summary["filled_qty"] = row["filled"]
        return summary

    orders = status.get("orders")
    result["orders"] = None if orders is None else [order_summary(row) for row in orders]
    if not status["continuous"]:
        try:
            rows = op.manage(dict(id=identity, operation="HISTORY", section="decisions", offset="0"))["data"]
        except (ValueError, OSError, subprocess.SubprocessError):
            result["decision"] = "UNKNOWN"
        else:
            if len(rows) == 1:
                result["decision"] = rows[0].get("disposition")
    return result


def local_markets(args):
    # The shipped runtime owns both roots. Command arguments cannot supply
    # a module path, a catalog file, a profile or an executable.
    sys.path.insert(0, str(PROGRAM / "tools" / "research"))
    from myrmeon_markets import local_market_capabilities, run_local_market
    configured = os.environ.get("MYRMEON_DATA_ROOT", "").strip()
    if configured:
        data = Path(configured).expanduser()
    elif os.name == "nt":
        data = Path(os.environ.get("LOCALAPPDATA") or Path.home() / "AppData/Local") / "Myrmeon/data"
    else:
        data = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share") / "myrmeon"
    options = dict(program_root=PROGRAM, data_root=data, paper=not args.research_only,
                   expected_sha256=args.expected_sha256)
    if args.command == "local-markets":
        return local_market_capabilities(**options)
    return run_local_market(**options, market_id=args.market_id, operation=args.operation)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    if any(arg.partition("=")[0] == "--capital-management" for arg in sys.argv[1:]):
        parser.error(RETIRED_OPTION)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("local-markets", "run-local-market"):
        run = name == "run-local-market"
        market = commands.add_parser(name, help="Run one pinned synthetic profile" if run else
                                     "List configured synthetic markets at their recorded observation times")
        market.add_argument("--research-only", action="store_true", help="Exclude Paper permission")
        market.add_argument("--expected-sha256", required=run, help="Expected capabilities_sha256")
        if run:
            market.add_argument("market_id")
            market.add_argument("operation", choices=("OBSERVE", "BACKTEST", "PAPER"))
        market.set_defaults(run=local_markets)
    approval = commands.add_parser("approve-paper")
    approval.add_argument("--lane", required=True, type=Path)
    approval.add_argument("--input", help="Composed installation or exact resume review file, or - for JSON on stdin")
    approval.add_argument("--resume-paused-strategy", action="store_true",
                          help="Review a paused PAPER run without launching it or clearing a STOP")
    approval.add_argument("--strategy", help="Installed PAPER strategy for resume")
    approval.add_argument("--command-id", help="Reviewed resume command ID")
    approval.add_argument("--digest", help="Service resume request digest, required without --input")
    approval.add_argument("--gateway-approval-ref", help="Separate reference for shared PAPER gateway approval")
    approval.add_argument("--release-strategy-stop", action="store_true",
                          help="Review replacement and release of the existing scoped STOP")
    approval.add_argument("--delegate-paper-hours", type=int, metavar="HOURS")
    approval.add_argument("--delegated-only", action="store_true", help=argparse.SUPPRESS)
    approval.add_argument("--principal", help=argparse.SUPPRESS)
    approval.set_defaults(run=approve_paper)
    research = commands.add_parser("research-example")
    research.add_argument("--config-root", required=True, type=Path)
    research.set_defaults(run=research_example)
    example = commands.add_parser("lane-example")
    example.add_argument("--profile", choices=PROFILES, required=True)
    example.add_argument("--public-spot-symbol", help="Prepare a non-trading Paper profile for public Binance Spot research")
    example.add_argument("--output", required=True, type=Path)
    example.set_defaults(run=venue_example)
    request = commands.add_parser("live-request")
    request.add_argument("--input", required=True, type=Path)
    request.add_argument("--output", required=True, type=Path)
    request.set_defaults(run=native_request)
    receipt = commands.add_parser("contract-status", help="Read a personal desktop contract by ID or latest")
    receipt.add_argument("receipt")
    receipt.set_defaults(run=contract_status)
    connect = commands.add_parser("live-connect", help="Review an order or strategy. Personal orders use the desktop configuration root.")
    connect.add_argument("--config-root", required=True, type=Path)
    connect.add_argument("--pg-config", type=Path)
    connect.add_argument("--account")
    connect.add_argument("--input", type=Path, required=True)
    connect.add_argument("--language", choices=("en", "zh"), default="en")
    connect.add_argument("--start", action="store_true", help="Include startup and real execution in the reviewed action")
    consent = connect.add_mutually_exclusive_group()
    consent.add_argument("--confirm", help="Exact review SHA-256 after explicit operator confirmation")
    consent.add_argument("--window", action="store_true", help="Ask the operator once in a local Windows dialog")
    connect.set_defaults(run=connect_live)
    lane = commands.add_parser("prepare")
    for key in ("spec", "pg-config", "lane"):
        lane.add_argument("--" + key, required=True, type=Path)
    lane.add_argument("--account", help="Select the configured account if multiple Live accounts match")
    lane.add_argument("--strategy-request", help="Composed strategy file, or - to read JSON on stdin")
    lane.add_argument("--single-execution-id", help="PAPER or LIVE_CONTROLLED only. Real orders use live-connect or the desktop")
    lane.add_argument("--price-band-bps", type=int, help="Price-band width in basis points (0–10000)")
    lane.add_argument("--rate-capacity", type=int, help="Maximum burst tokens for this Gateway writer")
    lane.add_argument("--rate-refill-per-second", type=int, help="Token refill per second for this Gateway writer")
    expiry = lane.add_mutually_exclusive_group()
    expiry.add_argument("--strategy-authorization-expires-at-ns", type=int,
                        help="UTC Unix nanosecond expiry for the reviewed Live strategy")
    expiry.add_argument("--strategy-authorization-expires-at", type=authorization_expiry_ns,
                        dest="strategy_authorization_expires_at_ns",
                        help="Explicit offset, e.g. 2026-12-27T12:00:00-05:00 or 2026-12-27 12:00 PM EST")
    lane.add_argument("--delegate-paper-hours", type=int, metavar="HOURS",
                      help="Explicitly delegate first Paper installs for this new simulated lane for HOURS")
    lane.set_defaults(run=prepare)
    capital = commands.add_parser("capital", help="Review and operate a native Live capital grant")
    capital_actions = capital.add_subparsers(dest="capital_action", required=True)
    for operation in ("grant", "revoke", "delegate", "status", "preflight", *CAPITAL_ACTIONS):
        command = capital_actions.add_parser(operation)
        if operation == "delegate":
            command.add_argument("--lane", required=True, type=Path)
            command.add_argument("--output", required=True, type=Path, help="New private host capability file")
        elif operation not in ("grant", "revoke"):
            endpoint = command.add_mutually_exclusive_group(required=True)
            endpoint.add_argument("--lane", type=Path, help="Operator-owned lane directory")
            endpoint.add_argument("--capability", type=Path, help="Owner-issued private scoped capability")
            command.add_argument("--principal", help="Approved principal for local operator access")
        if operation == "status":
            command.add_argument("--grant-id", required=True)
            command.add_argument("--grant-generation", required=True, type=int)
            command.add_argument("--execution-id", help="Inspect the original single execution and receipt")
            command.set_defaults(input=None)
        else:
            command.add_argument("--input", required=True, help="Reviewed JSON file, or - for standard input")
        command.set_defaults(run=capital_command)
    repair = commands.add_parser("repair-paper")
    for key in ("lane", "service", "journal", "venue", "output"):
        repair.add_argument("--" + key, type=Path)
    repair.set_defaults(run=repair_paper)
    for key in ("start", "status", "stop", "recover", "shutdown", "live-inspect", "live-verify", "live-authorize"):
        command = commands.add_parser(key)
        command.add_argument("--lane", required=True, type=Path)
        command.set_defaults(run=lane_command)
        if key == "stop":
            command.add_argument("--command-id")
            command.add_argument("--reason", default="operator stop")
        if key == "recover":
            command.add_argument("--approval")
        if key == "live-authorize":
            command.add_argument("--reviewed-sha256", help="Explicit digest for an existing local operator review")
    from myrmeon_upgrade import upgrade
    update = commands.add_parser("upgrade", help="Preview an upgrade without applying changes")
    update.add_argument("--program", type=Path, default=PROGRAM)
    update.add_argument("--package", type=Path, required=True)
    update.add_argument("--sha256", help="Published ZIP SHA-256")
    update.add_argument("--apply", action="store_true", help="Retired. Use scripts/install_release.ps1.")
    update.add_argument("--parent-skill", type=Path, help="Retired. Upgrade the optional host entry separately.")
    update.set_defaults(run=upgrade)
    background = commands.add_parser("backtest-service")
    background.add_argument("--python", type=Path, default=Path(sys.executable))
    background.set_defaults(run=lambda args: subprocess.call([binary("myrmeon-supervisor"), "--backtest-service",
                            str(args.python.resolve()), str(PROGRAM / "src/myrmeon/runtime/mcp_server.py")]))
    args = parser.parse_args()
    try:
        result = args.run(args)
    except (ValueError, OSError, KeyError, TypeError, argparse.ArgumentTypeError, subprocess.SubprocessError) as error:
        print(error, file=sys.stderr)
        if isinstance(error, RecoveryFault):
            notice = _review_notice(error.context)
            if notice:
                print(notice, file=sys.stderr)
        return 2
    if isinstance(result, int):
        return result
    print(json.dumps(result, ensure_ascii=True))
    if args.command == "live-connect" and result.get("status") not in (
            "REVIEW_REQUIRED", "CANCELLED", "AUTHORIZED_NOT_STARTED", "SERVICE_AUTHORIZED",
            "ARMED", "AWAITING_JOURNAL", "DECIDED", "PERSONAL_ACCOUNT_ENABLED", "PERSONAL_ORDER_RECEIVED"):
        return 2
    if args.command == "capital" and result.get("status") not in ("OK", "PREFLIGHTED", "DURABLE", "UNBOUND", "NOT_FOUND"):
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
