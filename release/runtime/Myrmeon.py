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
                            capture_output=True, timeout=timeout, check=False)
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


def _recovery_database(lane, *, deadline=None):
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
    # The product currently ships no trusted record of a PostgreSQL cluster that
    # it created and manages. A loopback address in pg.json is only a connection
    # setting, not proof of ownership, so this path deliberately never launches
    # a database program or a local script. It only proves whether the exact
    # configured endpoint accepts a connection; the native Journal verifies
    # authentication, schema and ledger identity on startup.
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


RETIRED_OPTION = ("--capital-management has been removed. Discard unapproved drafts and regenerate "
                  "the account or strategy preview. Keep approved service files unchanged for recovery.")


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
    grant = spec.get("live_grant", {})
    single_id = getattr(args, "single_execution_id", None)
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
    personal = getattr(args,"personal_account",False)
    if personal and (not getattr(args,"manual_operator",False) or worker_request or grant
                     or service.get("execution_authorizations") or service.get("execution_risk",{}).get("manual_operator") != "personal-order-v1"):
        raise ValueError("Invalid personal account configuration")
    if mode == "LIVE" and not worker_request and not personal:
        raise ValueError("Set worker_request to a composed, reviewed native manifest and program JSON")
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
    for key in ("account_witness", "approval_file"):
        if key in recovery:
            recovery[key] = checked_path(recovery[key], source_dir)
    if "account_witness" in recovery:
        with Path(recovery["account_witness"]).open("rb") as stream:
            witness_sha = file_digest(stream, "sha256").hexdigest()
        if recovery.get("account_witness_sha256", witness_sha) != witness_sha:
            raise ValueError("The configured recovery account witness digest changed")
        recovery["account_witness_sha256"] = witness_sha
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
    journal_options = spec.get("journal", {})
    if not isinstance(journal_options, dict) or journal_options.keys() - {"identity_index", "rolling_prefix"}:
        raise ValueError("Lane journal options are identity_index and rolling_prefix")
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
    if mode == "LIVE" and not personal:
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


def delegation_binding(lane, generation, expiry):
    hashes = {}
    for name in ("service.json", "control.json", "venue.json"):
        with (lane / name).open("rb") as stream:
            hashes[name] = file_digest(stream, "sha256").hexdigest()
    return {"schema": "myrmeon-paper-install-delegation/1", "configuration": hashes,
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


def approve_paper(args):
    """Issue the exact Paper receipt under delegation or local operator confirmation."""
    import ctypes
    import msvcrt
    from ctypes import wintypes

    lane = args.lane.resolve(strict=True)
    service = document(lane / "service.json")
    control = document(lane / "control.json")
    if service["mode"] != "PAPER" or control["mode"] != "PAPER":
        raise ValueError("Paper installation requires a Paper lane")
    management = service["strategy_management"]
    store = lane / "approvals.json"
    if Path(management["approvals_file"]).resolve() != store or management["principal"] != control["principal"]:
        raise ValueError("Paper management configuration mismatch")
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
    approver = "delegated-paper-lane"
    if expiry is None:
        username = ctypes.create_unicode_buffer(257)
        length = wintypes.DWORD(len(username))
        if not ctypes.windll.advapi32.GetUserNameW(username, ctypes.byref(length)):
            raise ValueError("Unable to identify the local Windows operator")
        approver = username.value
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
    # MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2. No stdin or unattended confirmation option.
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
    if expiry is None and ctypes.windll.user32.MessageBoxW(None, message, "Myrmeon | Paper strategy", 0x124) != 6:
        return {"status": "CANCELLED"}
    with (lane / ".paper-approval.lock").open("a+b") as lock:
        lock.seek(0)
        msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        updated = native(*status_args)
        entries = native(*strategy_args).get("strategies")
        if (updated["auth_generation"] != generation or updated.get("stopped") or updated.get("gateway_stopped")
                or not updated.get("economic_restore_complete") or not isinstance(entries, list)
                or replacement_identity(entries[0] if entries else None) != identity
                or delegation_binding(lane, generation, 0)["configuration"] != configuration):
            raise ValueError("The lane, installed version or scoped STOP changed during Paper approval")
        approvals = document(store)
        if approvals["schema"] != "myrmeon-mcp-approvals/1" or not isinstance(approvals["approvals"], list):
            raise ValueError("Invalid Paper approvals store")
        row["expires_at_ns"] = time.time_ns() + 300_000_000_000
        if expiry is not None:
            if delegated_expiry(lane, service, generation, manifest["order_deadline_ns"], time.time_ns()) != expiry:
                raise ValueError("Paper delegation changed")
            row["approved_by"] = "delegated-paper-lane"
            row["expires_at_ns"] = min(row["expires_at_ns"], expiry)
        if hours is not None:
            write(lane / "paper-delegation.json", delegation_binding(
                lane, generation, time.time_ns() + hours * 3_600_000_000_000))
        approvals["approvals"].append(row)
        with TemporaryDirectory(dir=lane) as tmp:
            staged = Path(tmp) / "approvals.json"
            write(staged, approvals)
            os.replace(staged, store)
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


def review_components(service, inspection):
    """Cross-check the native inspection of the original document, never infer rights from absence."""
    fields = {"manual_operator", "strategy_grants", "funding_source", "required_components"}
    if not fields.issubset(inspection) or "capital_management" in inspection:
        raise ValueError("Incompatible Live inspection. Use matching runtime and bridge versions")
    grants = service.get("execution_authorizations", [])
    operator = service.get("execution_risk", {}).get("manual_operator")
    source = inspection["funding_source"]
    projected = inspection["strategy_grants"]
    legacy = service.get("capital_management", False)
    if (type(legacy) is not bool or operator != inspection["manual_operator"]
            or not isinstance(grants, list) or not isinstance(projected, list)
            or len(grants) != len(projected)):
        raise ValueError("Original Live identity mismatch")
    expected = {"journal", "reader", "service"}
    if grants:
        if legacy or source is not None or operator == "personal-order-v1":
            raise ValueError("Static grant identity mismatch")
        fields = ("strategy_id", "strategy_version", "manifest_digest", "program_digest", "authorization_ref",
                  "max_order_deadline_ns", "auth_generation", "expires_at_ns")
        for original, reviewed in zip(grants, projected):
            if (not isinstance(original, dict) or not isinstance(reviewed, dict) or not original.get("strategy_id")
                    or any(original.get(key) != reviewed.get(key) for key in fields)
                    or (original.get("single_execution") or {}).get("id") != reviewed.get("single_execution_id")):
                raise ValueError("Static grant scope mismatch")
        if not is_ticket_owner(service):
            expected.add("worker")
    elif source == "desk-tickets":
        if legacy or operator != "personal-order-v1":
            raise ValueError("Missing approved personal operator")
    elif source != "UNALLOCATED" or not legacy or operator is not None:
        raise ValueError("Missing approved funding source")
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
            report = document(report_path)
            if report.get("shutdown_command_id") == request["command_id"]:
                if report["state"] == "EXITED":
                    return report
                raise ValueError(report.get("shutdown_reason", report["state"]))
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
    if name == "live-authorize" and "capital_management" in service:
        raise ValueError(RETIRED_OPTION)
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
        if getattr(args, "replace_unused", None):
            account["replace_unused"] = dict(args.replace_unused, replacement_sha256=inspection["lane_sha256"])
        return native("myrmeon-control", "credentials", "authorize-live", request={**frozen, **account})


CAPITAL_ACTIONS = {"allocate": "ALLOCATE", "split": "SPLIT", "topup": "ADD_PRINCIPAL", "set-profit-policy": "SET_PROFIT_POLICY",
                   "settle": "SETTLE_PROFIT", "activate": "ACTIVATE_CONTRACT", "submit-single-contract": "ACTIVATE_CONTRACT"}


def capital_member(raw):
    if not isinstance(raw, dict) or not isinstance(raw.get("request"), dict):
        raise ValueError("Capital review requires a lane object and a request object")
    member = raw.copy()
    lane = Path(member.pop("lane")).resolve(strict=True)
    return {**member, "service_config": str(lane / "service.json"), "control_config": str(lane / "control.json")}


def capital_contract(request, mode):
    identity = {"grant_id", "grant_generation", "command_id", "allocation_id", "contract_id", "generation", "expires_at_ms", "kind"}
    if set(request) - identity - {"strategy_request", "execution_id","wind_down","personal_ticket_floor_v1","personal_ticket_cap_v1","personal_market_v1","personal_symbol_v1"} or not identity <= set(request):
        raise ValueError("Provide the grant, command, allocation and contract identity, expiry and composed strategy request")
    kind = request["kind"]
    execution_id = request.get("execution_id")
    if kind not in ("CONTINUOUS", "SINGLE_EXECUTION") or (kind == "SINGLE_EXECUTION") != (execution_id is not None):
        raise ValueError("Supply execution_id for a SINGLE_EXECUTION contract")
    strategy, validation = validated_live_request(request["strategy_request"], mode)
    digests = {entry["name"]: entry["sha256"] for entry in validation["digests"]["values"]}
    manifest = strategy["manifest"]
    definition = {"instrument": strategy["execution_scope"]["instrument"], "manifest": manifest, "program": strategy["program"]}
    if "personal_ticket_cap_v1" in request:
        if kind!="SINGLE_EXECUTION" or decimal_cash(request["personal_ticket_cap_v1"])<=0:
            raise ValueError("Invalid ticket cap")
        definition["personal_ticket_cap_v1"]=request["personal_ticket_cap_v1"]
    if "personal_symbol_v1" in request:
        definition["personal_symbol_v1"]=request["personal_symbol_v1"]
    if "personal_market_v1" in request:
        if (kind!="SINGLE_EXECUTION" or manifest["strategy_id"]!="desk-tickets"
                or strategy["execution_scope"]["product"]!="PREDICTION_CLAIM"
                or "personal_ticket_cap_v1" not in definition):
            raise ValueError("Market registration requires a personal prediction ticket")
        definition["personal_market_v1"]=request["personal_market_v1"]
    if "personal_ticket_floor_v1" in request:
        if kind!="SINGLE_EXECUTION":
            raise ValueError("Minimum repair requires a single ticket")
        definition["personal_ticket_floor_v1"]=request["personal_ticket_floor_v1"]
    if "wind_down" in request:
        if kind!="CONTINUOUS":
            raise ValueError("Exit rules require a continuous contract")
        manual_settings(dict(service=dict(domain=strategy["execution_scope"]),live_grant={}),strategy,request["wind_down"])
        definition["manual_exit"]=request["wind_down"]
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
        lines.append(tr("启用个人账户，不提交订单。","Activate personal account without submitting orders."))
    elif worker is None and lane["funding_source"] == "UNALLOCATED":
        lines.append(tr("仅绑定资金管理服务，未授予本金。", "Service binding only. No capital grant."))
    else:
        grant, = lane["strategy_grants"]
        single = grant.get("single_execution_id")
        lines.append(f'{tr("单次", "Once") if single else tr("持续策略", "Continuous")} · '
                     f'{label(grant["strategy_id"])} / {label(grant["strategy_version"])}')
        if single:
            rule, = worker["program"]["rules"]
            action = rule["action"]
            terms = [label(action["side"]), label(action["native_order"]["order_type"])]
            if action.get("reduce_only"):
                terms.append(tr("只减仓","Reduce only"))
            if "time_in_force" in action["native_order"]:
                terms.append(label(action["native_order"]["time_in_force"]))
            for key, cn, en in (("price", "限价", "Limit"), ("quantity", "数量", "Size"),
                                ("total_pusd", "含费预算 (pUSD)", "Budget incl. fees (pUSD)")):
                if key in action:
                    terms.append(f'{tr(cn, en)} {label(action[key]["value"])}')
            lines.append(" · ".join(terms))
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


def initial_readings(account):
    snapshot = native("myrmeon-control", "credentials", "read", account["account_id"])
    if (snapshot["account_id"] != account["account_id"] or snapshot["credential_revision"] != account["revision"]
            or snapshot["binding_comparison"] != "MATCH"
            or snapshot["local_live_sending_approval"] is not bool(account.get("_unused_binding"))):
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


def ticket_book(instrument, reuse):
    if isinstance(reuse, str) and instrument != reuse:
        return "desk-tickets-" + sha256(instrument.encode()).hexdigest()[:24]
    return "desk-tickets"


def ticket_settings(service,intent,*,reuse=False):
    # Only explicit, reviewed owner settings can replace template defaults.
    options=intent.get("ticket_settings",{})
    keys={"min_order_notional","max_open_orders","price_band_bps","max_in_flight_notional"}
    if not isinstance(options,dict) or set(options)-keys:
        raise ValueError("Invalid ticket limits")
    limits=service["limits"]
    for key,value in options.items():
        if key in ("max_open_orders","price_band_bps"):
            if type(value)!=int or not (0 if key=="price_band_bps" else 1) <= value <= (10000 if key=="price_band_bps" else 4096):
                raise ValueError(f"Invalid {key}")
        elif decimal_cash(value)<0 or (key!="min_order_notional" and not decimal_cash(value)):
            raise ValueError(f"Invalid {key}")
        limits[key]=value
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
    if (market.get("venue") == "binance" and market.get("product") == "SPOT"
            and order.get("side") == "BUY" and order.get("order_type") == "MARKET"):
        try:
            if 0 < decimal_cash(intent.get("max_order")) < decimal_cash(PERSONAL_UNBOUNDED):
                return
        except ValueError:
            pass
        raise ValueError("请填写本单最高支付金额（不含手续费）。 / Enter a finite payment cap for this order, excluding fees.")


def binance_connection(intent, account, expires, reuse=False, *, personal=False):
    if personal:
        check_personal_payment_cap(intent)
    binding_spec = intent["execution"]
    product = binding_spec["product"]
    perp = product == "PERP"
    base, quote, symbol = (binding_spec[k] for k in ("base", "quote", "instrument"))
    if (binding_spec["venue"] != "binance" or product not in ("SPOT","PERP")
            or account["venue"] != "binance" or account["product"] != product
            or base == quote or symbol != base + quote
            or any(not re.fullmatch(r"[A-Z0-9]{1,20}", x) for x in (base, quote))):
        raise ValueError("Expected exact Binance product and base/quote symbol")
    cap, limit, position = (decimal_cash(intent[k]) for k in ("capital","max_order","max_position_notional"))
    fees = intent["fee_upper_bps"]
    sale = not perp and intent["kind"]=="SINGLE_EXECUTION" and intent["order"].get("side")=="SELL"
    if not (cap > 0 and limit > 0 and (sale or limit <= cap) and position > 0 and type(fees) is int and 0 <= fees <= 10000):
        raise ValueError("Require positive position and order limits, capital and a fee ceiling")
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
    service["capital"]["cap"] = intent["capital"]
    service["limits"].update(max_order_notional=intent["max_order"],max_in_flight_notional=intent["max_order"],
                             max_open_orders=PERSONAL_OPEN_UNBOUNDED if personal else 1,max_position_notional=intent["max_position_notional"],
                             confirmed_position_basis="GROSS_PERP" if perp else "SPOT_REFERENCE")
    spec["live_grant"]["expires_at_ns"] = expires
    if intent["kind"] == "SINGLE_EXECUTION":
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
        terms = dict(order_type=order["order_type"])
        action = dict(kind="PLACE_NATIVE",side=order["side"],native_order=terms,quantity=dict(kind="CONST",value=order["quantity"]))
        if order.get("reduce_only"):
            action["reduce_only"]=True
        ticket_settings(service,intent,reuse=reuse)
        minimum = decimal_cash(service["limits"]["min_order_notional"])
        if limit < minimum:
            raise ValueError(f"Order cap below local minimum {minimum} {quote}")
        if market:
            if not perp and order["side"]=="BUY":
                terms["quote_notional_limit"]=intent["max_order"]
        else:
            check_ticket_value(order,minimum,limit,quote)
            terms["time_in_force"]=order["time_in_force"]
            action["price"]=dict(kind="CONST",value=order["price"])
        if not personal:
            scope = dict(venue="binance",product=product,instrument=symbol)
            book = binding(dict(scope,venue=reader["venue"]),"perp-book" if perp else "spot-book","BOOK_DELTA",reader["wire_protocol"]+"-wire/1",
                           ["bids","asks"],reader["authorized_scope"])
            book["required_depth"] = reader["publish_depth"]
            plan = compose("single-order",scope,book,[dict(id="submit",when=dict(kind="ALWAYS"),action=action)])
            if reuse:
                plan.update(strategy_id=ticket_book(scope["instrument"],reuse),strategy_version="v"+sha256(intent["execution_id"].encode()).hexdigest()[:24])
            request = native("myrmeon-replay","--research",request=dict(plan,action="compose"))["request"]
    else:
        request = intent["strategy"]
    if personal:
        request, owner = None, "desk-tickets"
    else:
        request, _ = validated_live_request(request,operator=True)
        owner = request["manifest"]["strategy_id"]
    if reuse:
        return spec, request
    balances = binance_opening(account,perp)
    selling_inventory = not perp and intent["kind"]=="SINGLE_EXECUTION" and order["side"]=="SELL"
    if not selling_inventory and decimal_cash(balances.get(quote,"0")) < cap:
        raise ValueError("Insufficient observed quote balance")
    service["balances"] = balances if perp else {base:"0",**balances}
    service["allocations"] = [dict(strategy=owner,asset=quote,amount="0" if selling_inventory else intent["capital"])]
    if "inventory" in binding_spec:
        inv = binding_spec["inventory"]
        if (perp or set(inv) != {"qty","cost"} or not 0 < decimal_cash(inv["qty"]) <= decimal_cash(balances.get(base,"0"))
                or decimal_cash(inv["cost"]) <= 0):
            raise ValueError("Expected available Spot inventory and verified cost basis")
        service["inventory"] = [dict(strategy=owner,asset=base,**inv)]
    if not perp and intent["kind"]=="SINGLE_EXECUTION" and order["side"]=="SELL":
        if decimal_cash(binding_spec.get("inventory",{}).get("qty","0")) < decimal_cash(order["quantity"]):
            raise ValueError("Sell exceeds assigned Spot inventory")
    return spec,request


def connection_plan(intent, account, expires, reuse=False, *, personal=False):
    if "execution" in intent:
        return binance_connection(intent,account,expires,reuse,personal=personal)
    # Reuse the shipped template, native claim mapping, IR composer and validator.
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
    cap = intent["capital"]
    limit = intent["max_order"]
    if not 0 < decimal_cash(limit) <= decimal_cash(cap):
        raise ValueError("Require 0 < order cap <= capital")
    # A personal wallet can keep a partial buy open while offering filled shares.
    # Explicit ticket settings and prior wallet policy still take precedence.
    service["limits"].update(max_order_notional=limit, max_in_flight_notional=limit,
                             max_open_orders=PERSONAL_OPEN_UNBOUNDED if personal else 1)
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
    service["capital"]["cap"] = cap
    spec["live_grant"]["expires_at_ns"] = expires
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
        if not personal:
            action = {"kind":"PLACE_NATIVE","native_order":{"order_type":tif},"side":side,
                      **{k:{"kind":"CONST","value":order[k]} for k in ("price",size)}}
            book = next((row for row in choice["source_bindings"] if row["channel"] == "BOOK_DELTA"), None)
            if book is None:
                raise ValueError("No native book binding")
            scope = {k: service["domain"][k] for k in ("venue", "product", "instrument")}
            plan = compose("single-order", scope, book, [{"id": "submit", "when": {"kind": "ALWAYS"}, "action": action}])
            if reuse:
                plan.update(strategy_id=ticket_book(scope["instrument"],reuse),strategy_version="v"+sha256(intent["execution_id"].encode()).hexdigest()[:24])
            request = native("myrmeon-replay", "--research", request={**plan, "action": "compose"})["request"]
    else:
        request = intent["strategy"]
    if personal:
        request = None
    else:
        request, _ = validated_live_request(request,operator=True)
    if reuse:
        return spec, request
    opening = initial_collateral(account)
    if decimal_cash(opening) < decimal_cash(cap):
        raise ValueError("Capital exceeds observed collateral")
    service["balances"] = {"pUSD": opening, instrument: "0"}
    service["allocations"] = [{"strategy": "desk-tickets" if personal else request["manifest"]["strategy_id"], "asset": "pUSD", "amount": cap}]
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


def owner_review_id(binding, replacement):
    if not replacement:
        return binding
    return sha256(json.dumps(["replace-unused/1", binding, replacement], sort_keys=True).encode()).hexdigest()


# Largest amount expressible by the public cash grammar. Zero denies all orders.
PERSONAL_OPEN_UNBOUNDED = 9007199254740991  # largest portable exact JSON integer
PERSONAL_UNBOUNDED = "999999999999999999.99999999"


def reviewed_wallet_input(root, lane):
    # Only a completed, hash-bound activation can establish a legacy field's source.
    folder = root/"manual-contracts"
    try:
        digest = document(lane/"launch.json")["review"]
        for path in folder.glob("*.review.json"):
            try:
                record = document(path)
                if record.get("review") != digest or record.get("lane") != lane.relative_to(root).as_posix():
                    continue
                stem = path.name.removesuffix(".review.json")
                if document(folder/(stem+".submitted.json")).get("review_sha256") != digest:
                    continue
                receipt = document(folder/(stem+".result.json"))
                if receipt.get("review_sha256") != digest:
                    continue
                intent = document(folder/(stem+".json"))
                if record["strategy"] == "personal-account":
                    approval = document(lane/"live-review.json")["lane"]["lane_sha256"]
                    if personal_fingerprint(lane,["personal-account/1",approval,True,intent]) == digest:
                        return intent
                elif record["strategy"] == "single-order" and document(lane/"connection.json")["review"] == connection_id(lane,intent,False):
                    return intent
            except (OSError,KeyError,ValueError,TypeError,AttributeError):
                continue
    except (OSError,KeyError,ValueError,TypeError):
        pass
    return None


def personal_wallet(service, prior=None, *, intent=None, original=None):
    allocation, = service["allocations"]
    if allocation["strategy"] != "desk-tickets":
        raise ValueError("Expected a personal account allocation")
    intent = intent or {}
    explicit = intent.get("ticket_settings",{})
    opening = service["balances"].get(allocation["asset"],"0")
    limits = service["limits"]
    limits.update(max_open_orders=explicit.get("max_open_orders", PERSONAL_OPEN_UNBOUNDED),
                  max_order_notional=PERSONAL_UNBOUNDED,
                  max_in_flight_notional=explicit.get("max_in_flight_notional",PERSONAL_UNBOUNDED),
                  price_band_bps=explicit.get("price_band_bps"))
    cap = PERSONAL_UNBOUNDED
    sources = {key:("EXPLICIT" if key in explicit or key in intent else "DEFAULT") for key in limits}
    sources["capital.cap"]="DEFAULT"
    if prior:
        if prior["domain"]["product"]!=service["domain"]["product"] or prior.get("quote",service.get("quote"))!=service.get("quote"):
            raise ValueError("Existing policy uses another product or currency")
        old = prior["limits"]
        old_settings = (original or {}).get("ticket_settings",{})
        former = prior.get("account_policy",{}).get("sources",{})
        legacy = prior.get("execution_risk",{}).get("manual_operator")!="personal-order-v1"
        for key,value in {**old,"capital.cap":prior["capital"]["cap"]}.items():
            source = former.get(key,"UNKNOWN")
            if original is not None and key not in former:
                if key in old_settings or key in ("max_position_notional","max_account_position_notional"):
                    source="EXPLICIT"
                elif key=="price_band_bps":
                    source="DEFAULT"
                elif key in ("max_order_notional","max_in_flight_notional","capital.cap"):
                    if value==PERSONAL_UNBOUNDED:
                        source="DEFAULT"
                    elif legacy and value==original.get("capital") and "max_in_flight_notional" not in old_settings:
                        source="TICKET"
            if key=="price_band_bps" and source=="DEFAULT" and key in explicit:
                continue
            if source in ("DEFAULT","TICKET") and key in ("max_open_orders","price_band_bps","max_order_notional","max_in_flight_notional","capital.cap"):
                continue
            if key in explicit and explicit[key]!=value:
                raise ValueError("Existing policy retained: "+key)
            if key=="capital.cap":
                cap=value
            else:
                limits[key]=value
            sources[key]=source
    allocation["amount"]=min((opening,cap),key=decimal_cash)
    service["capital"]["cap"]=cap
    service["account_policy"]=dict(schema="personal-policy/1",sources=sources)


def wallet_summary(service, keys, zh):
    def render(value):
        if isinstance(value,dict):
            return {k:(("关闭" if zh else "Off") if k=="price_band_bps" and v is None else render(v)) for k,v in value.items()}
        return ("仅受可用资金与风控约束" if zh else "Available funds and risk controls") if value in (PERSONAL_UNBOUNDED, PERSONAL_OPEN_UNBOUNDED) else value
    return json.dumps(render({k:service.get(k) for k in keys}),ensure_ascii=False)


def apply_personal_limits(service,intent):
    # A bounded order is already compiled with its own price/size or spend.
    # The owner controls aggregate exposure independently of that first ticket.
    limits=service["limits"]
    settings=intent.get("ticket_settings",{})
    capital=decimal_cash(intent["capital"])
    if decimal_cash(intent["max_order"])>capital:
        return  # inventory-backed sale
    inflight=settings.get("max_in_flight_notional",intent["capital"])
    if not decimal_cash(intent["max_order"])<=decimal_cash(inflight)<=capital:
        raise ValueError("Invalid owner in-flight ceiling")
    limits.update(max_order_notional=inflight,max_in_flight_notional=inflight)


def sole_execution_grant(svc):
    grants = svc.get("execution_authorizations")
    if not isinstance(grants, list) or len(grants) != 1 or not isinstance(grants[0], dict):
        raise ValueError("Expected exactly one original execution grant")
    grant, = grants
    if not all(isinstance(grant.get(k), str) and grant[k] for k in ("authorization_ref", "strategy_id")):
        raise ValueError("Incomplete original execution grant")
    return grant


def static_operator_grant(svc):
    grant = sole_execution_grant(svc)
    risk = svc.get("execution_risk")
    if (not isinstance(risk, dict) or risk.get("manual_operator") != grant["authorization_ref"]
            or not grant["authorization_ref"].startswith("operator-")):
        raise ValueError("Original operator binding changed")
    return grant


def is_ticket_owner(svc):
    try:
        grant = static_operator_grant(svc)
    except ValueError:
        return False
    return (not svc.get("allocations") and not svc.get("inventory")
            and grant["strategy_id"] == "single-order"
            and grant.get("single_execution") is not None
            and svc["execution_risk"].get("account_watch") is True)


def personal_margin_policy(domain):
    domain.update(margin_policy="FIXED_USDM_BOOKS_V1",perp_execution_policies=[dict(
        strategy="desk-tickets",instrument=domain["instrument"],authority_ref="personal-market-v1",
        opening_risk="VISIBLE_BOOK_ESTIMATE",close_position_sides=[])])
    domain.setdefault("spot_instruments",[])


def margin_review(svc,zh):
    pairs={svc["domain"]["instrument"]:"desk-tickets" if is_ticket_owner(svc) else svc["allocations"][0]["strategy"]}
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
                if owner=="@tickets":
                    owner=ticket_book(symbol,domain["instrument"])
                if not isinstance(owner,str) or not re.fullmatch("[a-zA-Z0-9_-]{1,64}",owner) or owner in assigned:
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


def ticket_floor_repair(service, intent):
    if intent["kind"]!="SINGLE_EXECUTION":
        return None
    limits=service["limits"]
    ceiling=min(decimal_cash(limits["max_order_notional"]),decimal_cash(limits["max_in_flight_notional"]))
    if decimal_cash(limits["min_order_notional"])<=ceiling:
        return None
    floor=intent.get("ticket_settings",{}).get("min_order_notional")
    # Legacy v1 repair accepts positive values only. Propose the smallest
    # representable unit for an impossible old template, subject to review.
    if floor is None and decimal_cash(limits["min_order_notional"])==1:
        floor="0.00000001"
    if not floor or not 0<decimal_cash(floor)<=ceiling:
        raise ValueError(f"原限额冲突。请在高级限额填写本单最低金额，大于 0 且不超过 {ceiling}。 / Conflicting limits. Set a positive local minimum up to {ceiling} for this ticket."
                         +ticket_risk_summary(service,True))
    return floor


def ticket_claim(intent):
    # The market identity is stable even as public quotes, descriptions and volume change.
    market=intent["market"]
    identity={k:market[k] for k in ("id","version","conditionId","outcomes","negRisk",
              "clobTokenIds" if market["version"]=="v1" else "positionIds") if k in market}
    return dict(market=identity, asset_id=intent["asset_id"],
                tick_size=format(decimal_cash(intent["tick_size"]).normalize(),"f"),
                fee_upper_bps=intent["fee_upper_bps"])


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
    domain, venue, risk = svc["domain"], svc["venue"], svc["execution_risk"]
    account, quote = _desk_id(domain["account"]), _desk_id(svc["quote"])
    if svc["mode"] == "LIVE_CONTROLLED":
        if venue["adapter"] != "BINANCE_NATIVE_LOOPBACK" or not svc.get("capital_fixture_authority_dir"):
            raise ValueError("Expected a controlled desk fixture")
        local_addr(venue["addr"])
    elif (svc["mode"] != "LIVE" or venue["adapter"] != "BINANCE_NATIVE_LIVE"
          or "capital_fixture_authority_dir" in svc
          or venue.keys() - {"adapter", "credential_ref", "credential_revision", "timeout_ms", "recv_window_ms"}):
        raise ValueError("Expected the original native Binance spot desk")
    if (domain["venue"] != "binance" or domain["product"] != "SPOT"
            or venue["credential_ref"] != account or type(venue["credential_revision"]) is not int
            or not 0 < venue["credential_revision"] < 2**63 or svc["execution_authorizations"] != []
            or risk["manual_operator"] != "personal-order-v1" or risk["account_watch"] is not True
            or "manual_exit" in risk or not svc.get("recovery")
            or any(row.get("spot_fees", {"basis":"QUOTE"})["basis"] != "QUOTE" for row in (domain, svc))):
        raise ValueError("Expected a Binance spot personal account with quote fees")
    book, = svc["allocations"]
    if book["strategy"] != "desk-tickets" or book["asset"] != quote:
        raise ValueError("Expected the original personal settlement book")
    return dict(schema="myrmeon-desk-principal/1", book="desk-tickets", rule="REVOLVING",
                venue="binance", product="SPOT", mode=svc["mode"], account=account, settlement_asset=quote)


def _desk_binding(svc, status):
    """Only the private native owner can attest the approved Live credential and opening."""
    if svc["mode"] == "LIVE_CONTROLLED" and "desk_binding" not in status:
        return _desk_digest(svc)
    binding = status.get("desk_binding")
    if (svc["mode"] != "LIVE" or status.get("type") != "CAPITAL_RESULT"
            or not isinstance(binding, str) or not re.fullmatch(r"[0-9a-f]{64}", binding)
            or binding in ("0" * 64, _desk_digest(svc))):
        raise ValueError("Missing independent native desk binding")
    return binding


def _desk_first_terms(terms, source):
    if set(terms) != {"grant_id", "principal_limit", "max_reinvest_bps", "instruments", "tasks"}:
        raise ValueError("Specify only the initial grant, limits, instruments and task terms")
    limits, owners, rotation = {}, {}, []
    for task, rule in terms["tasks"].items():
        if type(rule["allow_rotation"]) is not bool:
            raise ValueError("Explicit task rotation permission required")
        if rule["allow_rotation"]:
            rotation.append(task)
        owners[task] = _desk_set(rule["strategies"])
        limits[task] = {key: value for key, value in rule.items() if key not in ("allow_rotation", "strategies")}
    return dict(grant_id=terms["grant_id"], grant_generation=1, principal_limit=terms["principal_limit"],
                instruments=_desk_set(terms["instruments"]), max_reinvest_bps=terms["max_reinvest_bps"],
                task_limits=limits, principal_source=dict(source, strategies_by_task=owners, rotation_tasks=sorted(rotation)))


def _desk_check_terms(svc, source, request):
    _desk_label(request["grant_id"])
    limit = decimal_cash(request["principal_limit"])
    if (not 0 < limit <= decimal_cash(svc["capital"]["cap"]) or limit >= decimal_cash(PERSONAL_UNBOUNDED)
            or type(request["max_reinvest_bps"]) is not int or not 0 <= request["max_reinvest_bps"] <= 10000
            or svc["mode"] == "LIVE" and request["max_reinvest_bps"] != 0):
        raise ValueError("Invalid grant ceiling or reinvestment percentage")
    routes = _desk_set(request["instruments"])
    if routes != request["instruments"] or not set(routes).issubset(desk_routes(svc)):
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
                       "grant_generation","principal_limit","max_reinvest_bps","instruments",
                       "task_limits","principal_source"}
            or type(grant["revoked"]) is not bool or grant["principal"] != "private-operator"
            or grant["credential_binding"] != binding or type(grant["expires_at_ms"]) is not int
            or not 0 < grant["expires_at_ms"] < 2**63 or type(grant["grant_generation"]) is not int
            or not 0 < grant["grant_generation"] < 2**63):
        raise ValueError("Expected the original confirmed desk grant")
    if exit_at_ms is None:
        if grant["revoked"]:
            raise ValueError("Revoked desk grant")
    elif not grant["revoked"] and grant["expires_at_ms"] > exit_at_ms:
        raise ValueError("A one-time exit requires an expired or revoked grant")
    return grant


def desk_authorization_plan(svc, status, *, command_id, expires_at_ms, now_ms, terms=None):
    """Build one review, without dispatch or allocation. Native control injects principal and binding."""
    from copy import deepcopy
    if (type(now_ms) is not int or type(expires_at_ms) is not int or not 0 <= now_ms < expires_at_ms < 2**63):
        raise ValueError("An explicit future authorization expiry in milliseconds is required")
    try:
        if status.get("type", "CAPITAL_RESULT") != "CAPITAL_RESULT":
            raise ValueError("Expected native capital status")
        source = _desk_source(svc)
        binding = _desk_binding(svc, status)
        if terms is not None:
            fields = {"type", "status"}
            if svc["mode"] == "LIVE":
                fields.update(("desk_binding", "source_balance"))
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
            operation = "RENEW"
            request = deepcopy(_confirmed_desk_grant(status, binding))
            if request["expires_at_ms"] >= expires_at_ms or request["grant_generation"] == 2**63 - 1:
                raise ValueError("Only an unchanged desk grant can be extended")
            for key in ("principal", "credential_binding", "revoked"):
                del request[key]
            request["grant_generation"] += 1
        _desk_check_terms(svc, source, request)
        request.update(action="AUTHORIZE", command_id=_desk_label(command_id), expires_at_ms=expires_at_ms)
        plan = dict(operation=operation, principal="private-operator", service_sha256=_desk_digest(svc),
                    credential_revision=svc["venue"]["credential_revision"], request=request)
        if svc["mode"] == "LIVE":
            plan["desk_binding"] = binding
        return dict(plan, review_sha256=_desk_digest(plan))
    except (KeyError, TypeError, AttributeError) as error:
        raise ValueError("Incomplete desk authorization or native status") from error


def _desk_return_limit(capital, task_id, book):
    """Cross-check the native flat-book projection. Do not release losses or other cash."""
    revolving = book["revolving"]
    principal = decimal_cash(book["principal"])
    managed = decimal_cash(book["managed_principal"])
    trading = decimal_cash(book["trading_limit"])
    free = decimal_cash(book["free_cash"])
    committed = decimal_cash(capital["task_committed"][task_id])
    allocated = decimal_cash(capital["allocated_principal"])
    grant = capital["grant"]
    task_limit = decimal_cash(grant["task_limits"][task_id]["max_principal"])
    if (not principal <= committed <= allocated
            or decimal_cash(capital["remaining_principal"]) != max(0, decimal_cash(grant["principal_limit"]) - allocated)
            or decimal_cash(capital["task_remaining"][task_id]) != max(0, task_limit - committed)
            or principal != managed + decimal_cash(revolving["principal_loss"])
            or trading != managed + decimal_cash(book["available_reinvestment"])
            or free != trading + decimal_cash(revolving["protected_recovery"])
            or decimal_cash(book["cash_within_book_limit"]) != trading
            or decimal_cash(book["unsettled_profit"])):
        raise ValueError("Inconsistent desk principal evidence or unsettled cash")
    return managed


def desk_principal_plan(svc, status, *, command_id, action, allocation_id, amount,
                        task_id=None, strategy_id=None, allow_additional_principal=None):
    """Review principal only. Native admission rechecks time, contracts, obligations and cash at posting."""
    if action not in ("ALLOCATE", "ADD_PRINCIPAL", "RETURN_PRINCIPAL"):
        raise ValueError("Unsupported desk principal action")
    return _desk_posting_plan(svc, status, command_id, action, allocation_id, amount,
                              task_id, strategy_id, allow_additional_principal)


def desk_split_plan(svc, status, *, command_id, source_allocation_id, allocations):
    """Review one atomic split. Both destinations inherit the source task."""
    return _desk_posting_plan(svc, status, command_id, "SPLIT", source_allocation_id, allocations=allocations)


def _desk_split_targets(capital, book, allocations):
    task_id = book["task_id"]
    grant = capital["grant"]
    scope = grant["principal_source"]
    if (not isinstance(allocations, list) or len(allocations) != 2
            or task_id not in scope["rotation_tasks"]):
        raise ValueError("A split requires two new strategies and approved task rotation")
    ids = {row["allocation_id"] for row in capital["allocations"]}
    strategies = {row["strategy_id"] for row in capital["allocations"]}
    targets = []
    remaining = _desk_return_limit(capital, task_id, book)
    for row in allocations:
        if (not isinstance(row, dict)
                or set(row) != {"allocation_id", "strategy_id", "amount", "allow_additional_principal"}):
            raise ValueError("Specify only the new allocation, strategy, amount and top-up permission")
        allocation = _desk_label(row["allocation_id"])
        strategy = _desk_id(row["strategy_id"])
        additional = row["allow_additional_principal"]
        amount = decimal_cash(row["amount"])
        if (allocation in ids or strategy in strategies or strategy not in scope["strategies_by_task"][task_id]
                or type(additional) is not bool or additional and (
                    book["allow_additional_principal"] is not True
                    or not grant["task_limits"][task_id]["allow_additional_principal"])):
            raise ValueError("Split destination conflicts with task, book or top-up permissions")
        if not 0 < amount <= remaining:
            raise ValueError("Split exceeds confirmed idle principal or has a nonpositive amount")
        remaining -= amount
        ids.add(allocation)
        strategies.add(strategy)
        text = row["amount"]
        targets.append(dict(row, amount=text.rstrip("0").rstrip(".") if "." in text else text))
    return targets


def desk_exit_plan(svc, status, *, command_id, allocation_id, amount, now_ms, expires_at_ms):
    """Review one principal-only exit. This never renews the grant or submits a command."""
    if (type(now_ms) is not int or type(expires_at_ms) is not int
            or not 0 <= now_ms < expires_at_ms < 2**63 or expires_at_ms - now_ms > 60_000):
        raise ValueError("A desk exit must expire within the next 60 seconds")
    return _desk_posting_plan(svc, status, command_id, "EXIT_PRINCIPAL", allocation_id, amount,
                              None, None, None, now_ms=now_ms, expires_at_ms=expires_at_ms)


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
        if (capital["pending"] is not None or decimal_cash(capital["pending_return_principal"]) != 0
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
            if (type(book["financial_revision"]) is not int or book["financial_revision"] != balance["financial_revision"]
                    or book.get("financial_view_unavailable_reason") or book.get("net_realized_profit") is None
                    or decimal_cash(book["deployed_capital"]) or decimal_cash(book["revolving"]["deficit"])):
                raise ValueError("Reconcile the existing book before moving principal")
        scope = grant["principal_source"]
        task = grant["task_limits"][task_id]
        if strategy_id not in scope["strategies_by_task"][task_id]:
            raise ValueError("Strategy outside the approved task")
        # A zero commitment still records funding history after a complete return.
        known = task_id in capital["task_committed"]
        if not known and any(row["task_id"] == task_id for row in books):
            raise ValueError("Missing original task commitment")
        if known:
            decimal_cash(capital["task_committed"][task_id])
        remaining = decimal_cash(capital["remaining_principal"])
        task_remaining = decimal_cash(capital["task_remaining"][task_id])
        free = decimal_cash(balance["free"])
        if action == "SPLIT":
            request["allocations"] = _desk_split_targets(capital, book, allocations)
        elif action in ("RETURN_PRINCIPAL", "EXIT_PRINCIPAL"):
            if value > _desk_return_limit(capital, task_id, book):
                raise ValueError("Return exceeds confirmed idle principal or requires settlement")
            if action == "EXIT_PRINCIPAL":
                request.update(financial_revision=balance["financial_revision"], expires_at_ms=expires_at_ms)
            else:
                request["other_cash"] = "0"
        else:
            if (known or allow_additional_principal) and not task["allow_additional_principal"]:
                raise ValueError("Task does not allow further funding")
            if action == "ALLOCATE" and known and task_id not in scope["rotation_tasks"]:
                raise ValueError("Strategy rotation is not authorized for this task")
            if action == "ADD_PRINCIPAL" and book["allow_additional_principal"] is not True:
                raise ValueError("Existing allocation disallows additional principal")
            if value > min(free, remaining, task_remaining, decimal_cash(task["max_principal"])):
                raise ValueError("Insufficient source cash or approved principal")
        plan = dict(operation=action, principal=grant["principal"], service_sha256=_desk_digest(svc),
                    credential_revision=svc["venue"]["credential_revision"], task_id=task_id, strategy_id=strategy_id,
                    grant=deepcopy(grant), source_balance=deepcopy(balance), allocation=deepcopy(book),
                    remaining_principal=capital["remaining_principal"], task_remaining=capital["task_remaining"][task_id],
                    task_committed=capital["task_committed"].get(task_id), request=request)
        return dict(plan, review_sha256=_desk_digest(plan))
    except (KeyError, TypeError, AttributeError) as error:
        raise ValueError("Incomplete desk principal terms or native status") from error


def desk_principal_confirmation(plan, review_sha256):
    """Confirm the original preview. The service reconstructs the same digest before posting."""
    from copy import deepcopy
    original = {key: value for key, value in plan.items() if key != "review_sha256"}
    if (original.get("operation") not in ("ALLOCATE", "ADD_PRINCIPAL", "RETURN_PRINCIPAL", "SPLIT")
            or plan.get("review_sha256") != review_sha256 or _desk_digest(original) != review_sha256):
        raise ValueError("Desk posting differs from the reviewed terms")
    return dict(action="CONFIRM_PRINCIPAL", command=deepcopy(original["request"]), review_sha256=review_sha256)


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
        return dict(plan, action="AUTHORIZE", principal_limit=amount, max_reinvest_bps=0,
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
                expires_at_ms=grant["expires_at_ms"], instruments=sorted(grant["instruments"]),
                max_reinvest_bps=grant["max_reinvest_bps"], task=task)


def desktop_funding_summary(plan, zh):
    unit = plan["asset"]
    amount = plan["allocation"]
    total = plan["principal_limit"]
    task = plan["task"]["max_principal"]
    rate = plan["max_reinvest_bps"]
    additional = plan["task"]["allow_additional_principal"]
    if zh:
        return (f"\n从未分配现金拨入 {amount} {unit} · 授权总额 {total} · 桌面任务上限 {task}"
                f"\n最高复投 {rate} 基点 · 任务后续拨款{'允许' if additional else '禁止'} · 本次不追加已有分账")
    return (f"\nDraw {amount} {unit} from unallocated cash · Grant limit {total} · Desktop task limit {task}"
            f"\nReinvestment ceiling {rate} bps · Further task draws {'allowed' if additional else 'disabled'} · No top-up")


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


def book_status(lane, svc, book, digest):
    """Called after the bridge verifies the review and current lane binding."""
    ref = book["contract"]
    if not re.fullmatch("desk-[0-9a-f]{32}", ref):
        raise ValueError("Invalid contract reference")
    folder = lane / ("flow-"+ref)
    if folder.resolve()!=folder or document(folder/"review.json") != dict(review=digest, book=book):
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
                 grant_id="desk-"+sha256(svc["timeline"].encode()).hexdigest()[:24])
    with TemporaryDirectory(dir=lane) as tmp:
        path = Path(tmp)/"query.json"
        write(path,query)
        response = native("myrmeon-control","--config",str(lane/"control.json"),"--action","capital",
                          "--principal","private-operator","--request",str(path))
    if (response.get("status")=="UNBOUND" and book["renew"] and set(commands)=={"grant"}
            and stages["grant"]["status"]!="DURABLE"):
        return dict(contract=ref,stages=stages,worker=None,projection="UNBOUND")
    if response.get("status")!="OK" or "receipts" not in response:
        raise ValueError("Original command receipts unavailable")
    for name, command in commands.items():
        found = next((r for r in response["receipts"] if r["receipt"]["command_id"]==command["command_id"]),None)
        if found:
            stages[name].update(found)
        elif stages[name].get("status")=="DURABLE":
            raise ValueError("Recorded receipt missing from the original service")
    worker = None
    if stages["activate"]["status"]=="DURABLE" and ref in response["current_contracts"]:
        worker = next((w for w in response["workers"] if w["strategy_id"]==book["strategy"]),None)
    return dict(contract=ref, stages=stages, worker=worker, funding=book["funding"])


def personal_book(lane, svc, intent, request, expires, review, *, submit=False):
    """Use only the owner's authenticated control path, never a second ledger."""
    mode = svc['mode']
    desk = 'private-operator'
    single = intent['kind'] == 'SINGLE_EXECUTION'
    scope = {k:svc['domain'][k] for k in ('venue','instrument','product')}
    routes = desk_routes(svc)
    scope['instrument'] = request['execution_scope']['instrument']
    new_claim = (single and is_ticket_owner(svc) and scope['venue']=='polymarket'
                 and scope['product']=='PREDICTION_CLAIM' and scope['instrument'] not in routes
                 and request['manifest']['strategy_id']=='desk-tickets')
    symbol=scope["instrument"]
    new_symbol=(scope["venue"]=="binance" and scope["product"] in ("SPOT","PERP")
                and symbol not in routes and symbol.endswith(svc["quote"])
                and re.fullmatch("[A-Z0-9]{1,20}",symbol[:-len(svc["quote"])]) is not None)
    if (request['execution_scope'] != scope or scope['instrument'] not in routes and not (new_claim or new_symbol)
            or single and intent.get('wind_down')):
        raise ValueError('This contract requires a different execution route or exit policy')
    strategy = request['manifest']['strategy_id']
    if scope['product']=='PERP':
        fixed={r['instrument']:r['strategies'] for r in svc['domain'].get('spot_instruments',[])}
        if is_ticket_owner(svc):
            fixed[svc["domain"]["instrument"]]=["desk-tickets"]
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
    def status(execution_id=None):
        with TemporaryDirectory(dir=lane) as tmp:
            path = Path(tmp)/'query.json'
            query = dict(action='STATUS')
            if execution_id:
                query['execution_id'] = execution_id
            write(path, query)
            r = native('myrmeon-control','--config',str(lane/'control.json'),'--action','capital',
                       '--principal',desk,'--request',str(path))
        if execution_id:
            return r
        if r.get('status')=='UNBOUND':
            return {}
        if r.get('status')!='OK' or r['capital']['projection']!='DURABLE':
            raise ValueError(r.get('reason','Account reconciliation pending'))
        return r['capital']
    try:
        state = status()
    except (ValueError, subprocess.TimeoutExpired) as exc:
        raise ValueError(f"Check My contracts → original service / recovery. No new service created. {exc}") from exc
    grant = state.get('grant')
    if grant and "principal_source" in grant:
        raise ValueError("A desk grant cannot authorize a legacy funding or activation request")
    if grant and (grant['grant_id']!=pool or grant['revoked']):
        raise ValueError('Original account grant is revoked or belongs to another owner')
    previous = next((c for c in state.get('contracts',[]) if c['strategy_id']==strategy),None)
    if single and not previous and scope['product']!='PERP' and intent.get("order",{}).get("side")=="SELL":
        raise ValueError("No existing ticket inventory. Initial holdings stay with their original strategy")
    if previous and (not single or previous['kind']!='SINGLE_EXECUTION'):
        raise ValueError('Use a distinct strategy ID. A running strategy cannot be overwritten')
    if previous:
        old = status(previous['execution_id'])
        expired_unsent = (old.get('state') == 'EXPIRED_BEFORE_DISPATCH' and not old.get('receipt')
                          and old.get('execution_id') == previous['execution_id'])
        if old.get('status') != 'OK' or not (expired_unsent or (old.get('state') == 'DECIDED' and old.get('receipt'))):
            raise ValueError('Previous ticket has not reached a recorded decision. Check its receipt first')
    if single and status(intent['execution_id']).get('status') not in ('NOT_FOUND','UNBOUND'):
        raise ValueError('Execution ID already submitted or unavailable. Check the original receipt')
    book = next((b for b in state.get('allocations',[]) if b['strategy_id']==strategy),None)
    if book and (book['allocation_id']!=key or (decimal_cash(book['principal'])!=decimal_cash(amount)
            and not (single and is_ticket_owner(svc) and decimal_cash(amount)<decimal_cash(book['principal'])))):
        raise ValueError('This book already has a different principal. No top-up was made')
    if book and book.get("task_id") != "desktop":
        raise ValueError("Existing book belongs to another task")
    funding = desktop_funding_plan(svc, intent, strategy, state, reuse=bool(book))
    generation = previous['generation']+1 if previous else 1
    expiry_ms = expires//1_000_000
    grant_number = grant['grant_generation'] if grant else 1
    renew = funding["action"] == "AUTHORIZE"
    if not renew and (svc['domain']['instrument'] if new_claim or new_symbol else scope['instrument']) not in grant.get('instruments',[]):
        raise ValueError('Instrument outside the existing reviewed account window')
    if not renew and grant['expires_at_ms'] < expiry_ms:
        if not (single and is_ticket_owner(svc)):
            raise ValueError('Contract exceeds the confirmed account window. Choose an earlier expiry')
        # A later ticket may only shorten its own deadline, never extend the active grant.
        expiry_ms=grant['expires_at_ms']
    context = dict(grant_id=pool,grant_generation=grant_number)
    payload = dict(**context,command_id=ref,allocation_id=key,contract_id=ref,generation=generation,
                   kind=intent['kind'],expires_at_ms=expiry_ms,strategy_request=request)
    if single:
        payload['execution_id']=intent['execution_id']
        if strategy.startswith("desk-tickets") and "max_order" in intent:
            payload["personal_ticket_cap_v1"]=intent["max_order"]
    if "wind_down" in intent:
        payload["wind_down"]=intent["wind_down"]
    if new_symbol:
        payload["personal_symbol_v1"]=dict(base=symbol[:-len(svc["quote"])],quote=svc["quote"],
            primary_owner="desk-tickets" if is_ticket_owner(svc) else static_operator_grant(svc)["strategy_id"],
            owner=strategy,fee_upper_bps=svc["fee_bps"])
    if new_claim:
        if intent['order']['side']=='SELL' and not previous:
            raise ValueError("No personal inventory in this account")
        payload['personal_market_v1']=ticket_claim(intent)
    floor=ticket_floor_repair(svc,intent)
    if floor is not None:
        payload["personal_ticket_floor_v1"]=floor
    exact = capital_contract(payload,mode)
    preview = dict(contract=ref, strategy=strategy, generation=generation, grant=grant_number,
                   allocate=not book, renew=renew, funding=funding, previous=previous and previous['contract_id'])
    preview["activation_sha256"] = sha256(json.dumps(exact,sort_keys=True).encode()).hexdigest()
    if expiry_ms!=expires//1_000_000:
        preview["effective_expiry_ms"]=expiry_ms
    if new_symbol:
        preview.update(instrument=symbol,symbol_binding=payload["personal_symbol_v1"])
    if new_claim:
        preview.update(instrument=scope["instrument"],market_binding=payload["personal_market_v1"])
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
    def checked(action,doc,expected="DURABLE"):
        stage = "activate" if action=="submit-single-contract" else action
        if stage=="grant":
            command = dict(doc["lanes"][0]["request"],action="AUTHORIZE",grant_id=pool)
            command["expires_at_ms"] = authorization_expiry_ns(command.pop("expires_at"))//1_000_000
        elif stage in ("preflight","activate"):
            command = dict(exact,action="ACTIVATE_CONTRACT")
        else:
            command = dict(doc,action="ALLOCATE")
        book_record(folder,stage,command)
        try:
            result = call(action,doc)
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
                    expires_at=intent["expires_at"],max_reinvest_bps=funding["max_reinvest_bps"],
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
    activated=checked('submit-single-contract' if single else 'activate',pre['activation_arguments'])
    return dict(status='CONTRACT_COMMITTED',strategy=strategy,contract=ref,receipt=activated['receipt'],
                execution_id=intent.get('execution_id'))


def desktop_binding(root, account, *, deadline=None):
    """The approved digest selects the owner, even before a Supervisor was launched."""
    matches = []
    parent = root / "live" / ("owner-" + account["account_id"])
    legacy = root.parent / "live" / parent.name
    for folder in (parent, legacy):
        if folder.resolve() != folder:
            raise ValueError("Unexpected account workspace path")
        for path in folder.glob("*/service*.json"):
            if path.name not in ("service.json", "service.before-fee-fix.json"):
                continue
            if path.resolve() != path or not path.is_file():
                raise ValueError("Unexpected account configuration path")
            limits = {} if deadline is None else {"timeout": _recovery_budget(deadline,45)}
            check = native("myrmeon-control", "credentials", "inspect-binding", request=dict(
                account_id=account["account_id"], expected_revision=account["revision"], service_config=str(path)), **limits)
            if check["state"] != "OTHER":
                matches.append((path, check))
    if len(matches) != 1:
        raise ValueError("无法唯一核实当前授权，未更改账户。 / Cannot identify the approved configuration. Account unchanged.")
    path, check = matches[0]
    if check["state"] in ("EXPIRED_UNUSED","EXPIRED_REJECTED"):
        return None, dict(service_config=str(path), previous_sha256=check["previous_sha256"])
    if (path.parent.parent == parent and path.name == "service.json"
            and re.fullmatch("[0-9a-f]{24}",path.parent.name) and (path.parent/"launch.json").is_file()):
        return path.parent, None
    raise ValueError("原授权仍有效或已有交易责任，保留原账户。 / Active approval or prior economic history. Original owner retained.")


def ticket_risk_summary(service,zh):
    lim=service["limits"]
    names=[("min_order_notional","最低金额","Minimum"),("max_order_notional","单笔上限","Order cap"),
           ("max_in_flight_notional","在途上限","In flight"),("max_position_notional","持仓上限","Position cap"),
           ("max_open_orders","活动单上限","Open orders"),("price_band_bps","价格带 bps","Band bps")]
    return "\n"+ " · ".join(f"{cn if zh else en} {lim[key]}" for key,cn,en in names if key in lim)


def additional_contract(args, lane, intent, account, expires):
    """Reuse only the identified launched account binding."""
    svc = document(lane/"service.json")
    risk = svc.get("execution_risk")
    if isinstance(risk, dict) and risk.get("manual_operator") == "personal-order-v1":
        raise ValueError("在此合同入口，个人账策略拨款和激活尚未开放，仍可按原单核账。 / "
                         "This contract workflow cannot fund or activate strategies on a personal account. "
                         "You can still reconcile existing orders.")
    try:
        original_grant = static_operator_grant(svc)
    except ValueError as exc:
        raise ValueError(f"Original account identity could not be confirmed. {exc}") from exc
    if (svc["mode"]!="LIVE" or svc["domain"]["account"]!=account["account_id"]
            or svc["venue"]["credential_revision"]!=account["revision"]
            or document(lane/"control.json")["principal"]!="private-operator"):
        raise ValueError("Original account identity or credential revision differs")
    if svc['domain']['product']=='PERP' and svc['domain'].get('margin_policy')!='FIXED_USDM_BOOKS_V1':
        raise ValueError("This account uses an exclusive margin contract")
    if "additional_markets" in intent:
        raise ValueError("Additional markets must be declared on the original service")
    if intent.get("execution",{}).get("inventory"):
        raise ValueError("Additional contracts cannot import inventory")
    effective=intent
    if intent["kind"]=="SINGLE_EXECUTION":
        fields=("min_order_notional","max_open_orders","max_in_flight_notional","price_band_bps")
        fixed={k:svc["limits"][k] for k in fields if svc["limits"][k] is not None}
        floor=ticket_floor_repair(svc,intent)
        if floor is not None:
            if not getattr(args,"personal_desktop",False):
                raise ValueError("Personal desktop confirmation required")
            fixed["min_order_notional"]=floor
        if any(fixed.get(k)!=v for k,v in intent.get("ticket_settings",{}).items()):
            raise ValueError("原账户已确认其他限额。 / Reviewed account limits differ. Existing orders and limits unchanged."
                             +ticket_risk_summary(svc,args.language=="zh"))
        if is_ticket_owner(svc) or floor is not None:
            effective=dict(intent,ticket_settings=fixed)
    spec,request = connection_plan(effective,account,expires,reuse=svc['domain']['instrument'])
    proposed = spec["service"]
    route = request["execution_scope"]["instrument"]
    new_symbol=(svc["domain"]["venue"]=="binance" and route not in desk_routes(svc)
                and getattr(args,"personal_desktop",False) and proposed["domain"]["product"]==svc["domain"]["product"]
                and route==proposed["base"]+svc["quote"])
    if new_symbol and is_ticket_owner(svc) and intent["kind"]=="SINGLE_EXECUTION":
        spec,request=connection_plan(effective,account,expires,reuse=route)
    if (svc["domain"]["product"]=="PERP" and intent["kind"]=="SINGLE_EXECUTION"
            and intent["order"]["order_type"]=="MARKET" and not intent["order"].get("reduce_only")
            and not any(p.get("instrument")== (svc["domain"]["instrument"] if new_symbol else route) and p.get("strategy")==request["manifest"]["strategy_id"]
                        and p.get("opening_risk")=="VISIBLE_BOOK_ESTIMATE"
                        for p in svc["domain"].get("perp_execution_policies",[]))):
        raise ValueError("该标的未授权市价开仓估值，请用带限价的 IOC 或 FOK。 / Market entry estimate not authorized for this symbol.")
    # Native admission also applies the digest-bound ticket cap.
    if (is_ticket_owner(svc) and intent["kind"]=="SINGLE_EXECUTION"
            and decimal_cash(intent["max_order"])<=decimal_cash(svc["limits"]["max_order_notional"])):
        proposed["limits"]["max_order_notional"]=svc["limits"]["max_order_notional"]
    claims=proposed["venue"].get("claims",[])
    static_routes=desk_routes(svc)
    new_claim=(len(claims)==1 and route not in static_routes and is_ticket_owner(svc)
               and getattr(args,"personal_desktop",False) and intent["kind"]=="SINGLE_EXECUTION"
               and svc["domain"]["venue"]=="polymarket" and svc["domain"]["product"]=="PREDICTION_CLAIM")
    if new_claim:
        # Recompose under the original personal book. A new strategy ID would
        # require a second allocation and make the first ticket retain the cash.
        spec,request=connection_plan(effective,account,expires,reuse=route)
        if request["execution_scope"]["instrument"]!=route or proposed["base"]!=route:
            raise ValueError("Outcome identity changed during ticket preparation")
    elif not new_symbol and static_routes.get(route)!=proposed["base"]:
        raise ValueError("该账户未绑定此交易路径。 / No compatible account route")
    if claims:
        for claim in ([] if new_claim else claims):
            original=next((c for c in svc["venue"]["claims"] if c["asset_id"]==claim["asset_id"]),None)
            if not original or ticket_claim(original)["market"]!=ticket_claim(claim)["market"] or decimal_cash(original["tick_size"])!=decimal_cash(claim["tick_size"]):
                raise ValueError("市场或价格步长已变化。 / Reviewed market or tick differs")
            if original["fee_upper_bps"]!=claim["fee_upper_bps"]:
                raise ValueError("该市场费率上限不符。 / Market fee ceiling differs")
        if intent["kind"]=="SINGLE_EXECUTION" and "total_pusd" in intent["order"]:
            units=int(decimal_cash(intent["order"]["total_pusd"])*1000000)
            principal=units*10000//(10000+(claims[0]["fee_upper_bps"] if new_claim else svc["fee_bps"]))
            if principal<=0 or principal<decimal_cash(proposed["limits"]["min_order_notional"])*1000000:
                raise ValueError("Funded principal below local minimum after reserve")
    if (svc.get("perp")!=proposed.get("perp") or (not claims and svc["fee_bps"]!=proposed["fee_bps"])
            or svc["quote"]!=proposed["quote"]
            or any(decimal_cash(svc["limits"].get(key,"0"))!=decimal_cash(proposed["limits"].get(key,"0"))
                   for key in ("max_order_notional","max_in_flight_notional","max_position_notional"))):
        raise ValueError("市场、费率或限额与原账户不一致。 / Market, fees or limits differ from the running service. Keep the original risk settings"
                         +ticket_risk_summary(svc,args.language=="zh")+f" · {svc['fee_bps']} bps")
    if intent.get('execution_id')==(original_grant.get('single_execution') or {}).get('id') and intent.get('execution_id'):
        raise ValueError("This execution ID already belongs to the original order")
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
                       expires_at_ns=preview.get("effective_expiry_ms",expires//1_000_000)*1_000_000,
                       single_execution_id=intent.get("execution_id"))])
        display = live_review_text(dict(lane=summary),request,args.language=="zh")
        display += ticket_risk_summary(svc,args.language=="zh")
        if new_symbol:
            display += ("\n新增标的与归属 " if args.language=="zh" else "\nNew symbol and owner ") + route+" · "+preview["strategy"]
        if new_claim:
            display += ("\n本单结果代币与费率上限 " if args.language=="zh" else "\nTicket outcome token and fee ceiling ") + str(claims[0]["asset_id"]) + " · " + str(claims[0]["fee_upper_bps"]) + " bps"
        if intent["kind"]=="SINGLE_EXECUTION":
            display += ("\n本单上限 " if args.language=="zh" else "\nTicket cap ")+intent["max_order"]
        if intent["kind"]=="SINGLE_EXECUTION" and floor is not None:
            prior=svc["limits"]["min_order_notional"]
            display += (f"\n仅本单调整本机最低金额 {prior} → {floor}。不改变账户上限、其他合同或交易所要求。" if args.language=="zh" else
                        f"\nThis ticket only: change local minimum {prior} → {floor}. Account ceilings, other contracts and venue rules remain unchanged.")
        display += ("\n费率上限 " if args.language=="zh" else "\nFee ceiling ") + str(intent["fee_upper_bps"])+" bps"
        if claims:
            display += fee_scope_summary(svc,args.language=="zh")
        display += desktop_funding_summary(preview["funding"], args.language=="zh")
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


def _missing_recovery_evidence(lane, epoch=None, writer_instance_id=None):
    """Presentation-only tags; the native recovery result remains authoritative."""
    try:
        diagnostic = document(lane / "service-status.recovery.json")
        if (epoch is None or diagnostic.get("current_epoch") != epoch
                or not isinstance(writer_instance_id, str) or not writer_instance_id
                or diagnostic.get("writer_instance_id") != writer_instance_id):
            return []
        differences = diagnostic.get("witness_differences")
        if not isinstance(differences, list):
            return []
        tags = []
        for prefix, label in (("VENUE_TAPE:", "VENUE_TAPE"), ("TERMINAL_WITNESS:", "TERMINAL_WITNESS"),
                              ("ACCOUNT_WITNESS:", "ACCOUNT_WITNESS"),
                              ("NATIVE_RECOVERY_EVIDENCE:", "NATIVE_QUERY_FAILED"),
                              ("EXTERNAL_ACCOUNT_WITNESS_REQUIRED:", "EXTERNAL_ACCOUNT_WITNESS_REQUIRED")):
            if any(isinstance(row, str) and row.startswith(prefix) for row in differences):
                tags.append(label)
        return tags
    except (OSError, ValueError, TypeError):
        return []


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
            or current.get("gateway_stopped") is not False or current.get("economic_restore_complete") is not True):
        raise RecoveryFault("RECOVERY_STOP_REMAINS_ACTIVE" if current.get("stopped") or current.get("gateway_stopped")
                            else "RECOVERY_ACCOUNT_NOT_READY","账户尚未就绪，请核对停止保护和恢复状态。 / Account not ready. Check STOP and recovery status.",
                            phase="account",component="service")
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
        _await_personal_readers(lane, launch, before.get("writer_instance_id"), min(deadline-3,time.monotonic()+35))
        return _confirm_personal_status(lane, before, deadline)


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
    if state.get("send_control")=="AUTHORIZED" and not state.get("stopped") and state.get("economic_restore_complete"):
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
                detail={"reason": reason},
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
        missing = (_missing_recovery_evidence(
                       lane, state.get("restore_epoch"), state.get("writer_instance_id"))
                   if reason == "VENUE_RECONCILIATION_REQUIRED" else [])
        missing_text = ""
        if missing:
            names = {"VENUE_TAPE": "场所成交/终态导出", "TERMINAL_WITNESS": "场所终态证据",
                     "ACCOUNT_WITNESS": "账户余额/持仓快照",
                     "NATIVE_QUERY_FAILED": "原生只读查询失败",
                     "EXTERNAL_ACCOUNT_WITNESS_REQUIRED": "外部整户见证"}
            missing_text = " 缺少：" + "、".join(names.get(name, name) for name in missing) + "。"
        raise RecoveryFault(
            code, f"{label}。{missing_text}本次恢复未提交新订单，也不会自动重发原订单。 / Account recovery did not become ready. No new order was submitted and no old order was replayed.",
            phase="account", component="service", retryable=False, submitted=False,
            detail={"reason": reason if isinstance(reason,str) else None, "missing_evidence": missing},
        )


def personal_control(lane, operation, request_id, *, timeout=45, **fields):
    with TemporaryDirectory(dir=lane) as tmp:
        path = Path(tmp) / "personal.json"
        write(path, dict(operation=operation, request_id=request_id, **fields))
        result = native("myrmeon-control", "--config", str(lane/"control.json"),
                        "--action", "personal-order", "--request", str(path), timeout=timeout)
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
                 max_order=amount(intent["max_order"]), fee_upper_bps=intent["fee_upper_bps"])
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


def personal_account(args, lane, intent, account, expiry, replacement=None):
    """Separate account approval. This path never submits an order."""
    prior=None
    if replacement:
        account=dict(account,_unused_binding=replacement)
        prior=document(Path(replacement["service_config"]))
    lane=lane.with_name(sha256(("wallet-v3:"+lane.name+":"+(replacement or {}).get("previous_sha256","")).encode()).hexdigest()[:24])
    if not lane.exists():
        if args.confirm:
            raise ValueError("Account preview missing")
        spec, _ = connection_plan(intent, account, expiry, personal=True)
        svc = spec["service"]
        spec.pop("worker_request", None)
        spec.pop("live_grant", None)
        spec["principal"] = "private-operator"
        svc["execution_authorizations"] = []
        svc.setdefault("execution_risk", {}).update(manual_operator="personal-order-v1", account_watch=True)
        original = reviewed_wallet_input(args.config_root,Path(replacement["service_config"]).parent) if replacement else None
        personal_wallet(svc,prior,intent=intent,original=original)
        if "additional_markets" in intent:
            prepare_desk_routes(spec, intent)
        if svc["domain"]["product"] == "PERP":
            personal_margin_policy(svc["domain"])
        if "auto_restart" in spec:
            policy = spec["auto_restart"]
            policy["components"] = [k for k in policy["components"] if k != "worker"]
            if not policy["components"]:
                del spec["auto_restart"]
        lane.parent.mkdir(exist_ok=True)
        with TemporaryDirectory(dir=lane.parent) as scratch:
            path = Path(scratch)/"spec.json"
            write(path, spec)
            prepare(argparse.Namespace(lane=lane, account=account["account_id"], spec=path,
                    pg_config=args.pg_config or args.config_root/"pg.json", strategy_request=None,
                    manual_operator=True, personal_account=True))
    service = document(lane/"service.json")
    if ((lane/"launch.json").exists() or service.get("execution_risk",{}).get("manual_operator") != "personal-order-v1"
            or service["domain"]["account"] != account["account_id"]
            or service["venue"]["credential_revision"] != account["revision"]):
        raise ValueError("Account configuration changed or already started. Inspect its registration.")
    inspection = lane_command(argparse.Namespace(command="live-inspect", lane=lane))["lane"]
    pin = ["personal-account/1", inspection["lane_sha256"], args.start, intent]
    review = personal_fingerprint(lane, pin)
    zh = args.language == "zh"
    display = ("仅启用个人账户，不提交订单。启用后请重新预览订单。" if zh else
               "Enable the personal account only. No order submission. Preview the order again after activation.")
    display += "\n" + wallet_summary(service,("domain","capital","limits","fee_bps","allocations","inventory","perp"),zh)
    display += "\n" + ("风控来源 " if zh else "Risk sources ") + json.dumps(service["account_policy"]["sources"],sort_keys=True)
    if prior:
        unknown = [k for k,v in service["account_policy"]["sources"].items() if v=="UNKNOWN"]
        if unknown:
            display += "\n" + ("来源不明，保留原值 " if zh else "Unknown source, preserved ") + ", ".join(unknown)
        display += "\n" + ("迁移原账户，原限额 " if zh else "Migrate account, prior limits ") + wallet_summary(prior,("capital","limits"),zh)
    result = dict(lane=str(lane), review_sha256=review, strategy="personal-account", summary=display)
    if not args.confirm and not args.window:
        return dict(result,status="REVIEW_REQUIRED")
    if args.confirm != review and not (args.window and local_live_confirm(display,zh)):
        raise ValueError("Account review digest mismatch")
    if replacement:
        product=service["domain"]["product"]
        fresh={"pUSD":initial_collateral(account)} if product=="PREDICTION_CLAIM" else binance_opening(account,product=="PERP")
        nonzero=lambda rows:{k:decimal_cash(v) for k,v in rows.items() if decimal_cash(v)}
        if nonzero(fresh)!=nonzero(service["balances"]):
            raise ValueError("Opening balances changed. Preview the account again.")
    if account["verification"] != "LIVE_ACCOUNT_READ_VERIFIED":
        if lane_command(argparse.Namespace(command="live-verify",lane=lane)).get("verification") != "LIVE_ACCOUNT_READ_VERIFIED":
            raise ValueError("Account verification incomplete")
    if personal_fingerprint(lane,pin) != review or time.time_ns() >= expiry:
        raise ValueError("Account review expired or changed")
    if hasattr(args,"begin_submission"):
        args.begin_submission()
    ack = lane_command(argparse.Namespace(command="live-authorize",lane=lane,
                       reviewed_sha256=inspection["lane_sha256"],initial_or_same=True,replace_unused=replacement))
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
    token = terms["request_id"]
    deadline = time.monotonic() + 3
    while True:
        remaining = min(deadline - time.monotonic(), (expiry - time.time_ns()) / 1e9)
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
        if reply["status"] == "MARKET_SUBSCRIBED":
            return dict(result, status="MARKET_SUBSCRIBED", request_id=token)
        time.sleep(max(0, min(.25, deadline - time.monotonic())))
    return dict(result, status="MARKET_PENDING", request_id=token)


def personal_connect(args, root, lane, intent, account, expiry):
    check_personal_payment_cap(intent)
    personal_wait_policy(intent)
    if not account["live_enabled"]:
        if account.get("service_config") or account.get("approved_lane_sha256"):
            raise ValueError("Review the disabled account registration before activation")
        return personal_account(args,lane,intent,account,expiry)
    proposal_lane=lane
    config = account.get("service_config")
    if not config or document(Path(config)).get("execution_risk",{}).get("manual_operator")!="personal-order-v1":
        bound,replacement=desktop_binding(root,account)
        if replacement:
            return personal_account(args,root/"live"/("owner-"+account["account_id"])/lane.name,intent,account,expiry,replacement)
        config=str(bound/"service.json")
    path = Path(config)
    lane = path.parent
    if (path.name != "service.json" or path.resolve(strict=True) != path
            or lane.parent != root/"live"/("owner-"+account["account_id"])
            or not re.fullmatch("[0-9a-f]{24}", lane.name)):
        raise ValueError("Open the registered personal account workspace")
    service = document(path)
    if "account_policy" not in service and service.get("execution_risk",{}).get("manual_operator")=="personal-order-v1":
        if not (lane/"launch.json").exists() or (lane/"supervisor-report.json").exists() and document(lane/"supervisor-report.json").get("state")=="EXITED":
            _, replacement=desktop_binding(root,account)
            if replacement:
                return personal_account(args,proposal_lane,intent,account,expiry,replacement)
    if service.get("execution_risk",{}).get("manual_operator") != "personal-order-v1":
        bound, replacement = desktop_binding(root, account)
        if not args.start or replacement or bound != lane:
            raise ValueError("Existing account service binding changed")
        if "wait_policy" in intent:
            raise ValueError("Legacy contracts do not support a personal waiting policy")
        return additional_contract(args, bound, intent, account, expiry)
    if (service["domain"]["account"] != account["account_id"] or service["venue"]["credential_revision"] != account["revision"]
            or service.get("execution_risk",{}).get("manual_operator") != "personal-order-v1"):
        raise ValueError("Registered account requires migration or credential review")
    if not args.start:
        raise ValueError("Use --start for an explicit personal order review")
    spec,_ = connection_plan(intent,account,expiry,reuse=True,personal=True)
    scope = spec["service"]["domain"]
    if any(scope[k] != service["domain"][k] for k in ("venue","product","account")):
        raise ValueError("Personal account scope mismatch")
    try:
        state = native("myrmeon-control","--config",str(lane/"control.json"),"--action","status")
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        raise control_query_fault(exc) from exc
    if state.get("stopped") or not state.get("economic_restore_complete") or state.get("send_control")!="AUTHORIZED":
        raise ValueError("账户尚未就绪，未提交。请核对交易账户栏的状态，仅在显示「连接 / 恢复账户」时使用该操作。"
                         " Account not ready. No order submitted. Check the trading account bar and use Connect / restore account only when available.")
    terms = personal_terms(intent,scope,expiry,state["auth_generation"])
    token = terms["request_id"]
    response = personal_control(lane,"PREVIEW",token,terms=terms)
    digest = response.get("review_sha256")
    if not isinstance(digest,str) or not re.fullmatch("[0-9a-f]{64}",digest):
        raise ValueError("Missing service review digest")
    if "market_review_sha256" in response:
        market_digest = response["market_review_sha256"]
        market_cause = response.get("reason") == "EXECUTION_BOOK_SOURCE_PENDING" or (
            terms["order"]["product"] == "PREDICTION_CLAIM"
            and response.get("reason") == "ACCOUNT_INVENTORY_DEPENDENCIES_UNKNOWN")
        if (terms["wait_policy"] != "NO_WAIT" or response.get("allowed") is not False
                or response.get("verdict") != "BLOCKED" or not market_cause
                or not isinstance(market_digest, str) or not re.fullmatch("[0-9a-f]{64}", market_digest)
                or market_digest == digest):
            raise ValueError("Invalid market preparation review")
        return personal_market_review(args, lane, terms, intent, market_digest, expiry)
    pin = ["personal-order/1",terms,digest,intent]
    review = personal_fingerprint(lane,pin)
    zh = args.language == "zh"
    waiting = terms["wait_policy"] == "UNTIL_DEADLINE"
    if waiting:
        display = ("确认个人实盘订单，允许等待并自动提交至 " if zh else "Allow automatic submission when ready until ")
    else:
        display = ("确认个人实盘订单，未就绪时不排队。截止 " if zh else "Submit only when ready. No queue. Expires ")
    display += intent["expires_at"]
    display += "\n" + account["account_id"] + " · " + token + " · " + json.dumps(intent.get("outcome",""),ensure_ascii=True)
    if "asset_id" in intent:
        display += "\n" + json.dumps(dict(market=intent["market"]["id"],asset_id=intent["asset_id"],tick_size=intent["tick_size"]))
    display += "\n" + json.dumps({k:v for k,v in terms["order"].items() if k!="market_spec"},ensure_ascii=True)
    display += "\n" + ("当前账户政策 " if zh else "Active account policy ") + wallet_summary(service,("capital","limits","perp"),zh)
    if "budget" in response and "reserve" in response and "fee" in response:
        quote = response.get("quote", "")
        names = ("本单最高支付", "预计计价币手续费", "预计合计预留", "手动可用") if zh else (
            "Payment cap", "Estimated quote fee", "Estimated total hold", "Manual available")
        for label, key in zip(names, ("budget", "fee", "reserve", "available")):
            if response.get(key) is not None:
                display += f"\n{label} {response[key]} {quote}"
    verdict = response.get("verdict")
    if not ((verdict == "READY" and response.get("allowed") is True)
            or (waiting and verdict == "WAITABLE" and response.get("allowed") is False
                and response.get("reason"))):
        raise ValueError(display + "\n" + str(response.get("reason") or verdict or "UNKNOWN"))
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
    if hasattr(args,"begin_submission"):
        args.begin_submission()
    receipt = personal_control(lane,"SUBMIT",token,terms=terms,review_sha256=digest)
    pending = any(receipt.get(field)=="AWAITING_JOURNAL" for field in ("state","request","status"))
    return dict(result,status="AWAITING_JOURNAL" if pending else "PERSONAL_ORDER_RECEIVED",receipt=receipt)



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
            return op.confirm(identity,args.confirm)
        result = op.review(intent,account_id,args.language)
        if args.window:
            if not local_live_confirm(result["summary"],args.language=="zh"):
                return dict(status="CANCELLED")
            return op.confirm(result["id"],result["review_sha256"])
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
    if getattr(args, "personal_desktop", False) and "wait_policy" in intent:
        variants["SINGLE_EXECUTION"].add("wait_policy")
    if getattr(args, "manual_operator", False) and "ticket_settings" in intent:
        variants["SINGLE_EXECUTION"].add("ticket_settings")
    if getattr(args, "manual_operator", False) and "wind_down" in intent:
        variants["CONTINUOUS"].add("wind_down")
    if getattr(args,"manual_operator",False) and "additional_markets" in intent:
        common.add("additional_markets")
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
    account = live_account(market, args.account)
    owner = account["account_id"]
    if not re.fullmatch(r"[a-z0-9_-]{1,64}", owner):
        raise ValueError("Invalid configured account")
    base = root / "live"
    base.mkdir(parents=True, exist_ok=True)
    # Separate abandoned proposals without ever replacing a live owner.
    proposal = sha256(json.dumps(intent, sort_keys=True, allow_nan=False).encode()).hexdigest()[:24]
    lane = base / ("owner-" + owner) / proposal
    sys.path.insert(0, str(PROGRAM / "mcp"))
    from myrmeon_mcp_ledger import file_lock
    with file_lock(base / f"{owner}.lock", wait=False) as acquired:
        if not acquired:
            raise ValueError("ACCOUNT_BUSY: 账户正在处理另一项操作。 / Another account operation is in progress.")
        if getattr(args,"personal_desktop",False) and intent["kind"]=="SINGLE_EXECUTION":
            return personal_connect(args,root,lane,intent,account,expiry)
        if account['live_enabled'] and getattr(args,'manual_operator',False) and args.start and not (lane/'launch.json').exists():
            if getattr(args, "personal_desktop", False):
                bound, replacement = desktop_binding(root, account)
                if replacement:
                    account = dict(account, _unused_binding=replacement)
                else:
                    return additional_contract(args,bound,intent,account,expiry)
            else:
                owners = [p.parent for p in lane.parent.glob("*/launch.json") if re.fullmatch("[0-9a-f]{24}", p.parent.name)]
                if len(owners)!=1 or owners[0].resolve()!=owners[0]:
                    raise ValueError("Cannot identify the original operator account owner")
                return additional_contract(args,owners[0],intent,account,expiry)
        return connect_locked(args, root, lane, intent, account, expiry)


def connect_locked(args, root, lane, intent, account, expiry):
    record = lane / "connection.json"
    replacement = account.get("_unused_binding")
    if not lane.exists():
        if args.confirm:
            raise ValueError("No pending review for this account")
        if account["live_enabled"] and not replacement:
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
            elif (getattr(args, "personal_desktop", False) and intent["kind"] == "CONTINUOUS"
                  and spec["service"]["domain"]["product"] == "PERP"):
                svc = spec["service"]
                svc["domain"].update(margin_policy="FIXED_USDM_BOOKS_V1", spot_instruments=[])
                svc["execution_risk"]["account_watch"] = True
        pooled = (getattr(args,"personal_desktop",False) and args.start
                  and intent["kind"]=="SINGLE_EXECUTION" and not spec["service"].get("inventory"))
        if pooled:
            svc=spec["service"]
            if svc["domain"]["product"]!="PERP" and intent["order"]["side"]=="SELL":
                raise ValueError("No assigned inventory for this sale")
            # The static manifest pins the reviewed terms but receives no allocation,
            # no Worker and no arm command. Only the journaled ticket book can trade.
            apply_personal_limits(svc,intent)
            svc["allocations"]=[]
            if svc["domain"]["product"]=="PERP":
                personal_margin_policy(svc["domain"])
                svc["execution_risk"]["account_watch"]=True
                if any("desk-tickets" in r["strategies"] for r in svc["domain"]["spot_instruments"]):
                    raise ValueError("Duplicate primary ticket owner")
        lane.parent.mkdir(exist_ok=True)
        with TemporaryDirectory(dir=lane.parent) as scratch:
            path = Path(scratch) / "spec.json"
            write(path, spec)
            write(path.parent / spec["worker_request"], request)
            prepare(argparse.Namespace(lane=lane, account=account["account_id"], spec=path, pg_config=pg,
                                       strategy_request=None, single_execution_id=intent.get("execution_id"),
                                       manual_operator=getattr(args,"manual_operator",False)))
        if pooled:
            supervisor = document(lane/"supervisor.json")
            del supervisor["components"]["worker"]
            policy = supervisor.get("auto_restart")
            if policy:
                policy["components"]=[name for name in policy["components"] if name!="worker"]
                if not policy["components"]:
                    del supervisor["auto_restart"]
            from myrmeon_mcp_ledger import atomic_write_text
            atomic_write_text(lane/"supervisor.json",json.dumps(supervisor))
        write(record, {"review": connection_id(lane, intent, False)})
    if replacement and (args.confirm or args.window):
        # The preview is not a reservation. Recheck open orders and the full
        # opening balances before replacing a never-used approval.
        prior = document(lane / "service.json")
        if account["venue"] == "polymarket":
            balances = {"pUSD": initial_collateral(account)}
        else:
            balances = binance_opening(account, account["product"] == "PERP")
        nonzero = lambda rows: {k:decimal_cash(v) for k,v in rows.items() if decimal_cash(v)}
        if nonzero(prior["balances"]) != nonzero(balances):
            raise ValueError("Opening balances changed. Review a new contract")
    if not record.is_file() or document(record)["review"] != connection_id(lane, intent, False):
        raise ValueError("Existing owner or request differs. Preserve the lane and reconcile it before changing contracts")
    binding = connection_id(lane, intent, args.start)
    review = owner_review_id(binding, replacement)
    service = document(lane / "service.json")
    first = None
    if is_ticket_owner(service):
        if not getattr(args, "personal_desktop", False) or not args.start:
            raise ValueError("Personal ticket requires the original desktop")
        _,ticket=connection_plan(intent,account,expiry,reuse=service["domain"]["instrument"])
        first=dict(contract="desk-"+review[:32],strategy=ticket["manifest"]["strategy_id"],
                   generation=1,grant=1,allocate=True,renew=True,previous=None,
                   funding=desktop_funding_plan(service,intent,ticket["manifest"]["strategy_id"],{}))
        if len(desk_routes(service))>1:
            first.update(instrument=service["domain"]["instrument"],instruments=sorted(desk_routes(service)))
        first["request_sha256"]=sha256(json.dumps(ticket,sort_keys=True).encode()).hexdigest()
        review=sha256(json.dumps([review,first],sort_keys=True).encode()).hexdigest()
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
    if (grant["expires_at_ns"] != expiry or grant.get("single_execution_id") != intent.get("execution_id")
            or inspected["account_id"] != account["account_id"]):
        raise ValueError("Execution scope mismatch")
    zh = args.language == "zh"
    display = live_review_text(summary, worker, zh) + ticket_risk_summary(service,zh)
    if is_ticket_owner(service):
        display += ("\n本单上限 " if zh else "\nTicket cap ")+intent["max_order"]
    if replacement:
        display += ("\n旧授权已过期，未启用或仅有拒单和停机记录。确认后新授权取代旧配置，不重发旧单。" if zh else
                    "\nReplace the expired, unused or rejected-only approval with this contract on confirmation. No old order will be retried.")
    if "additional_markets" in intent:
        display += ("\n登记行情标的（不自动下单）" if zh else "\nRegister feeds only ") + json.dumps(sorted(desk_routes(service)),ensure_ascii=True)
        if service["domain"]["product"]=="PERP":
            display += margin_review(service,zh)
    if private and intent["kind"] == "CONTINUOUS":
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
    if first:
        result.update(book=first,strategy=first["strategy"])
        result["summary"] += desktop_funding_summary(first["funding"],zh)
        result["summary"] += ("\n普通订单共用持仓分账 " if zh else "\nShared manual ticket book ") + first["strategy"]
        if service["domain"]["product"]=="PERP" and "additional_markets" not in intent:
            result["summary"] += margin_review(service,zh)
    if replacement:
        result["replacement"] = replacement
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
    if private and intent["kind"] == "CONTINUOUS" and hasattr(args, "callback_profile"):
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
                            reviewed_sha256=inspected["lane_sha256"], initial_or_same=True, replace_unused=replacement))
    if approved.get("approved_lane_sha256") != inspected["lane_sha256"]:
        raise ValueError("Approval not confirmed. Inspect the existing authorization")
    if not args.start:
        return dict(result, status="AUTHORIZED_NOT_STARTED")
    if connection_id(lane, intent, True) != binding or time.time_ns() >= expiry:
        raise ValueError("Authorized but changed or expired. Not started")
    if callback_root:
        return launch_reviewed(lane, result, grant, callback_root=callback_root)
    started=launch_reviewed(lane, result, grant)
    if first and started["status"]=="SERVICE_AUTHORIZED":
        expected=dict(first)
        del expected["request_sha256"]
        return {**started, **personal_book(lane,service,intent,ticket,expiry,owner_review_id(binding,replacement),submit=expected)}
    return started


def resume_owner(lane, *, deadline=None):
    """Reattach to a healthy owner or restart its exact journal. Never re-arm an order."""
    with _owner_recovery_lock(lane):
        _resume_owner_locked(lane, deadline=deadline)


@contextmanager
def _owner_recovery_lock(lane):
    from myrmeon_mcp_ledger import file_lock
    with file_lock(lane.parent.parent/(lane.parent.name[6:]+".lock"),wait=False) as acquired:
        if not acquired:
            raise ValueError("ACCOUNT_BUSY: 账户正在处理另一项操作。 / Another account operation is in progress.")
        yield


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
    report = document(lane/"supervisor-report.json")
    if not report.get("launch_id") or not (lane/"launch.json").is_file():
        raise ValueError("Missing original supervisor evidence")
    # Never start a competing supervisor when an old owner may be recovering.
    for row in [report,*report.get("components",{}).values()]:
        pid = row.get("pid")
        if not pid:
            continue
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
    account_only = "worker" not in expected or bool(sole_execution_grant(service).get("single_execution")) or (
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
            prefix = (personal and risk.get("manual_operator") == "personal-order-v1"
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
            if result.get("book") or "single_execution_id" not in grant:
                return dict(result, status="SERVICE_AUTHORIZED", pid=proc.pid)
            request = {"execution_id": grant["single_execution_id"],
                       **{key: grant[key] for key in ("program_digest", "manifest_digest", "expires_at_ns")}}
            with TemporaryDirectory(dir=lane) as tmp:
                path = Path(tmp) / "single.json"
                write(path, request)
                try:
                    reply = native("myrmeon-control", "--config", config, "--action", "arm-single-execution",
                                   "--request", str(path), "--command-id", request["execution_id"])
                except (ValueError, subprocess.SubprocessError, OSError):
                    return dict(result, status="SUBMISSION_UNKNOWN", execution_id=request["execution_id"])
            if reply.get("status") != "OK" or reply.get("execution_id") != request["execution_id"]:
                return dict(result, status="CHECK_SINGLE_RECEIPT", execution_id=request["execution_id"])
            return dict(result, status=reply["state"], execution_id=request["execution_id"], pid=proc.pid)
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
        status=dict(id=identity,orders_state="UNKNOWN",orders=page["data"],truncated=page["next_offset"] is not None,
                    continuous=document(folder/(identity+".json"))["kind"]=="CONTINUOUS",restored=None)
    if status.get("personal"):
        return status
    result = {key:status.get(key) for key in ("id","observed_at_ns","restored","stopped","orders_state",
        "unknown_count","position_count","unsettled","truncated","continuous")}
    if flow:
        result["book_status"] = flow
    result["orders"] = [{key:r[key] for key in ("state","status","filled_qty","reason","remaining_qty") if key in r}
                        for r in status["orders"]]
    if not status["continuous"]:
        try:
            rows = op.manage(dict(id=identity, operation="HISTORY", section="decisions", offset="0"))["data"]
        except (ValueError, OSError, subprocess.SubprocessError):
            result["decision"] = "UNKNOWN"
        else:
            if len(rows) == 1:
                result["decision"] = rows[0].get("disposition")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    if any(arg.partition("=")[0] == "--capital-management" for arg in sys.argv[1:]):
        parser.error(RETIRED_OPTION)
    commands = parser.add_subparsers(dest="command", required=True)
    approval = commands.add_parser("approve-paper")
    approval.add_argument("--lane", required=True, type=Path)
    approval.add_argument("--input", required=True, help="Composed request file, or - for JSON on stdin")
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
    lane.add_argument("--single-execution-id", help="Pin one explicitly submitted execution. Paper requires a fixed Spot target and separate scoped installation")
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
    update = commands.add_parser("upgrade")
    update.add_argument("--program", type=Path, default=PROGRAM)
    update.add_argument("--package", type=Path, required=True)
    update.add_argument("--sha256", help="Published ZIP SHA-256")
    update.add_argument("--apply", action="store_true")
    update.add_argument("--parent-skill", type=Path, help="Optional separately installed Parent SKILL.md")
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
