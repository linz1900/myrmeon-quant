"""Desktop-owned contract handoff. Optional sealed profiles retain their OS checks."""
from __future__ import annotations

import argparse
from contextlib import ExitStack
import ctypes
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import threading
import sys
import time
from hashlib import sha256
from uuid import uuid4

LOCK = threading.Lock()
SID = re.compile(r"S-1-5-21-(?:[0-9]+-){3}[0-9]+")
IDENTITY = re.compile(r"[0-9a-f]{32}")


def _desk_stage(review):
    action = ((review.get("book") or {}).get("funding") or {}).get("action")
    if action == "DESK_INITIAL":
        return {"desk_activation": True, "initial_funding": True}
    if action == "DESK_REUSE":
        return {"desk_activation": True}
    return {}


def _active_book_binding(lane_id, book):
    """Use the activated book from this receipt, including its original grant."""
    funding = book["funding"]
    if (funding["action"] != "DESK_REUSE"
            or any(type(n) is not int or n < 1 for n in (book["generation"], book["grant"]))
            or not all(isinstance(k, str) and k for k in (
                book["contract"], funding["allocation_id"], funding["grant_id"]))):
        raise ValueError("Invalid contract binding")
    return dict(lane_id=lane_id, contract_id=book["contract"], generation=book["generation"],
                grant_id=funding["grant_id"], grant_generation=book["grant"])


def _perp_order_binding(lane, review):
    """Recover the reviewed static USD-M allocation and grant from the original activation."""
    book = review["book"]
    funding = book["funding"]
    ref = book["contract"]
    if (funding.get("action") not in ("AUTHORIZE", "REUSE") or funding.get("product") != "PERP"
            or funding.get("source") != "UNALLOCATED" or funding.get("account") != review["account"]
            or funding.get("strategy") != book["strategy"] or review["strategy"] != book["strategy"]
            or not isinstance(ref, str) or not re.fullmatch(r"desk-[0-9a-f]{32}", ref)
            or not re.fullmatch(r"[a-z0-9_-]{1,64}", review["account"])
            or not re.fullmatch(r"[0-9a-f]{24}", lane.name)
            or review["lane"] != f"live/owner-{review['account']}/{lane.name}"
            or any(type(n) is not int or n < 1 for n in (book["generation"], book["grant"]))):
        raise ValueError("Invalid perpetual contract identity")

    def original(name):
        path = lane / ("flow-" + ref) / name
        if path.resolve(strict=True) != path or not path.is_file():
            raise ValueError("Invalid activation record path")
        value = json.loads(path.read_text(encoding="utf8"))
        if not isinstance(value, dict):
            raise ValueError("Invalid activation record")
        return value

    if original("review.json") != dict(review=review["review"], book=book):
        raise ValueError("Perpetual contract review changed")
    command = original("activate.json")
    action = command.pop("action", None)
    pin = sha256(json.dumps(command, sort_keys=True, allow_nan=False).encode()).hexdigest()
    contract = command.get("contract")
    if (action != "ACTIVATE_CONTRACT" or pin != book["activation_sha256"]
            or command.get("command_id") != ref or type(command.get("grant_generation")) is not int
            or command["grant_generation"] != book["grant"] or not isinstance(contract, dict)
            or contract.get("contract_id") != ref or type(contract.get("generation")) is not int
            or contract["generation"] != book["generation"] or contract.get("kind") != "CONTINUOUS"
            or contract.get("strategy_id") != book["strategy"] or contract.get("execution_id") is not None
            or not all(isinstance(k, str) and k for k in (contract.get("allocation_id"), command.get("grant_id")))):
        raise ValueError("Perpetual contract activation changed")
    return dict(allocation_id=contract["allocation_id"], order_binding=dict(
        lane_id=lane.name, contract_id=ref, generation=book["generation"],
        grant_id=command["grant_id"], grant_generation=book["grant"]))


def _order_binding(folder, identity, review, result):
    """Candidate for a read-only lookup. STATUS still verifies the original receipt."""
    try:
        account = review["account"]
        if not isinstance(account, str) or not re.fullmatch(r"[a-z0-9_-]{1,64}", account):
            return None
        lane = re.fullmatch(f"live/owner-{account}/([a-f0-9]{{24}})", review["lane"])
        book = review["book"]
        funding = book["funding"]
        if (not lane or book["strategy"] != review["strategy"]
                or result["status"] != "CONTRACT_COMMITTED"):
            return None
        if funding["action"] == "DESK_INITIAL":
            # The initial review identifies the funding request, not the contract.
            activation = folder / (identity + ".activation.json")
            if activation.is_symlink():
                return None
            book = json.loads(activation.read_text(encoding="utf8"))["book"]
            if (book["strategy"] != review["strategy"]
                    or book["funding"]["allocation_id"] != funding["allocation_id"]
                    or book["funding"]["grant_sha256"] != funding["grant_sha256"]):
                return None
        if book["contract"] != result["contract"]:
            return None
        if funding["action"] in ("AUTHORIZE", "REUSE"):
            return _perp_order_binding(folder.parent / review["lane"], review)
        return dict(order_binding=_active_book_binding(lane[1], book))
    except (OSError, ValueError, KeyError, TypeError, AttributeError, RuntimeError):
        return None


def normalize_contract(value):
    from myrmeon_proposals import normalize_contract as normalize
    return normalize(value)


def windows_security(paths):
    if os.name != "nt":
        raise ValueError("Operator isolation requires a separate Windows identity")
    # Only inspect paths supplied by our installed profile, never renderer paths.
    script = r'''$ErrorActionPreference='Stop'
    $paths = [Console]::In.ReadToEnd() | ConvertFrom-Json
    $rows = foreach ($p in $paths) {
      $item=Get-Item -LiteralPath $p -Force
      if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {throw 'Reparse point'}
      $acl=$item.GetAccessControl()
      @{path=$p;owner=$acl.GetOwner([Security.Principal.SecurityIdentifier]).Value;
        rules=@($acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier]) |
          ForEach-Object {@{sid=$_.IdentityReference.Value;allow=($_.AccessControlType -eq 'Allow');rights=[long]$_.FileSystemRights}})}
    }
    @{sid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value;paths=@($rows)} | ConvertTo-Json -Depth 6 -Compress'''
    shell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    proc = subprocess.run([str(shell), "-NoProfile", "-NonInteractive", "-Command", script],
                          input=json.dumps([str(p) for p in paths]), capture_output=True,
                          text=True, timeout=30, creationflags=subprocess.CREATE_NO_WINDOW)
    if proc.returncode:
        raise ValueError("Cannot verify operator identity and private filesystem permissions")
    return json.loads(proc.stdout)


def validate_security(policy, evidence):
    operator = policy.get("operator_sid", "")
    researcher = policy.get("research_sid", "")
    if (policy.get("schema") != "myrmeon-operator-profile/1" or not SID.fullmatch(operator)
            or not SID.fullmatch(researcher) or operator == researcher
            or evidence.get("sid") != operator):
        raise ValueError("Use the separate operator Windows account. Research identity cannot control Live")
    if not evidence.get("paths"):
        raise ValueError("Missing filesystem permission evidence")
    allowed = {operator, "S-1-5-18"}
    for row in evidence["paths"]:
        if row["owner"] not in allowed or not row["rules"]:
            raise ValueError("Operator files have an untrusted owner or missing ACL")
        if any(r["allow"] and r["rights"] and r["sid"] not in allowed for r in row["rules"]):
            raise ValueError("Operator files are accessible outside the operator identity")


def _remaining_timeout(deadline, limit):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise ValueError("RECOVERY_SYNC_TIMEOUT: Check the original account status before retrying.")
    return min(remaining, limit)


ACCOUNT_STOP = "ACCOUNT_EMERGENCY_STOP"


def _stop_binding(cli, lane, service):
    # The service digest was matched against the original registration. The
    # adjacent control file is separate and must lead to that same service.
    domain = service["domain"]
    control_path = lane / "control.json"
    scope = f"{domain['venue']}-{domain['instrument']}"
    if control_path.resolve(strict=True) != control_path:
        raise ValueError("Unexpected account control path")
    control = cli.document(control_path)
    if (control.get("mode") != "LIVE" or control.get("scope") != scope
            or control.get("principal") != "private-operator"
            or service["boot_file"] != str(lane / "boot")
            or control.get("control_addr") != service["bind"]
            or any(not service[k] or control.get(k) != service[k]
                   for k in ("token", "control_token", "boot_file", "timeline"))):
        raise ValueError("Account control binding differs")
    return dict(account_id=domain["account"], risk_domain=domain["risk_domain"],
                scope=scope, mode="LIVE", control_sha256=cli._desk_digest(control))


def _stop_target(cli, service, writer):
    # Opaque to the renderer. Bind a known writer even if STATUS later times out.
    # No path, credential or control token leaves the bridge.
    digest = cli._desk_digest(["personal-stop/1", service, writer])
    return json.dumps([digest, writer], separators=(",", ":"), sort_keys=True)


def _stop_writer(reply, binding):
    if (not isinstance(reply, dict) or any(reply.get(k) != binding[k]
            for k in ("account_id", "risk_domain", "mode", "scope"))
            or not isinstance(reply.get("writer_instance_id"), str)
            or not reply["writer_instance_id"]
            or not isinstance(reply.get("boot_namespace"), str) or not reply["boot_namespace"]
            or type(reply.get("writer_epoch")) is not int or reply["writer_epoch"] < 0):
        return None
    return {k: reply[k] for k in ("writer_instance_id", "boot_namespace", "writer_epoch")}


def _stop_evidence(reply, *, ack):
    def flag(key):
        value = reply.get(key)
        return value if type(value) is bool else None

    reason = reply.get("reason" if ack else "stop_reason")
    command = reply.get("command_id" if ack else "effective_stop_command_id")
    seq = reply.get("economic_stop_sequence")
    sequence = str(seq) if type(seq) is int and seq > 0 else None
    return dict(service_closed=flag("memory_gate_closed" if ack else "stopped"),
                gateway_closed=flag("gateway_stopped"),
                local_revoked=flag("durable_ack" if ack else "stop_durability"),
                journal_persisted=flag("journal_stop_durable") if sequence else None,
                sequence=sequence, observed_at_ms=time.time_ns() // 1_000_000,
                emergency=isinstance(reason, str) and "emergency" in reason.lower(),
                command_id=command if isinstance(command, str) else None)


def _market_reader_rows(status):
    """Bounded local telemetry. Join only an exact subscribed binding alias."""
    readers = status["market"]["readers"]
    sessions = status.get("sessions")
    sessions = sessions if isinstance(sessions, list) else []
    rows = []
    def count(n):
        return n if type(n) is int and 0 <= n < 2**53 else None
    for reader in readers[:64]:
        if not isinstance(reader, dict) or not isinstance(reader.get("bindings"), list):
            continue
        at = reader.get("last_input_ns")
        for binding in reader["bindings"][:64]:
            if not isinstance(binding, dict) or not all(isinstance(binding.get(k), str) and 0 < len(binding[k]) <= 128
                                                         for k in ("alias", "instrument", "product", "venue")):
                continue
            workers = {s["strategy"] for s in sessions if isinstance(s, dict)
                       and isinstance(s.get("strategy"), str) and 0 < len(s["strategy"]) <= 128
                       and isinstance(s.get("subscribed_aliases"), list)
                       and binding["alias"] in s["subscribed_aliases"]}
            rows.append(dict(venue=binding["venue"], product=binding["product"], symbol=binding["instrument"],
                             strategies=sorted(workers)[:32], gaps=count(reader.get("gaps")),
                             open_gaps=count(reader.get("open_book_gaps")), delivery_ms=count(reader.get("delivery_ms")),
                             last_input_ns=at if isinstance(at, str) and at.isascii() and at.isdigit() and len(at)<=19 else None))
            if len(rows) == 128:
                return rows
    return rows


def read_account_status(cli, lane, watch_required, summary, *, expected_scope=None, stop_binding=None):
    try:
        status = cli.native("myrmeon-control", "--config", str(lane / "control.json"),
                            "--action", "status", timeout=3)
    except (subprocess.TimeoutExpired, TimeoutError):
        summary["service_status"] = "control_unavailable"
        summary["allowed_actions"] = ["retry"]
        summary["detail"] = "CONTROL_QUERY_TIMEOUT"
        return None
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        summary["service_status"] = "control_unavailable"
        summary["allowed_actions"] = ["retry"]
        summary["detail"] = "CONTROL_QUERY_UNVERIFIED"
        if (isinstance(error, ValueError)
                and re.search(r"control connect: .*\(os error (?:61|111|10061)\)$", str(error))):
            try:
                report = cli.verified_owner_exit(lane)
            except (OSError, ValueError):
                summary["detail"] = "CONTROL_EXIT_UNVERIFIED"
                return None
            if {"journal", "service"} <= report["components"].keys():
                reason = cli.last_service_failure(lane, report) if hasattr(cli, "last_service_failure") else None
                summary.update(service_status="offline", allowed_actions=["resume"], detail=reason)
        return None
    if not isinstance(status, dict) or (expected_scope is not None and (
            status.get("mode") != "LIVE" or status.get("scope") != expected_scope
            or not status.get("writer_instance_id"))):
        summary.update(service_status="control_unavailable", allowed_actions=["retry"])
        return None
    if stop_binding is not None:
        writer = _stop_writer(status, stop_binding)
        if status.get("type") != "STATUS_REPORT" or writer is None:
            summary.update(service_status="control_unavailable", allowed_actions=["retry"],
                           detail="CONTROL_IDENTITY_UNVERIFIED")
            return None
        summary["stop_observation"] = _stop_evidence(status, ack=False)
    responsibilities = status.get("responsibilities") if isinstance(status.get("responsibilities"), dict) else {}
    risk = responsibilities.get("risk")
    risk = risk if isinstance(risk, dict) else {}
    runtime = risk.get("account_runtime")
    runtime = runtime if isinstance(runtime, dict) else {}
    watch = risk.get("account_watch")
    watch = watch if isinstance(watch, dict) else {}
    summary["last_sync_at_ns"] = watch.get("last_match_ns")
    if stop_binding is not None and isinstance(status.get("resumed_strategies"), list):
        summary["resumed_strategies"] = [v for v in status["resumed_strategies"] if isinstance(v, str)]
    if watch and watch.get("account") == summary.get("account_id") and watch.get("epoch") == status.get("restore_epoch"):
        summary["local_read"] = {
            "finished": watch.get("read_finished"), "matched": watch.get("read_matched"),
            "trusted": watch.get("trusted") is True and watch.get("state") == "MATCHED",
            "cash": watch.get("cash") if watch.get("trusted") is True else None,
        }
    market = status.get("market")
    if isinstance(market, dict) and isinstance(market.get("readers"), list):
        summary["market_data_disconnected"] = not market["readers"]
        summary["market_reader_rows"] = _market_reader_rows(status)
    scope = cli.personal_recovery_scope(status) if hasattr(cli, "personal_recovery_scope") else status
    summary["service_control"] = {
        "send_control": status.get("send_control"),
        "stopped": status.get("stopped"),
        "gateway_stopped": status.get("gateway_stopped"),
        "restore_epoch": status.get("restore_epoch"),
        "restore_reason": status.get("restore_reason"),
        "recovery_basis": scope.get("recovery_basis"),
        "active_stop": scope.get("active_stop"),
        "order_isolation": scope.get("order_isolation"),
        "personal_review_ready": (stop_binding is not None and hasattr(cli, "personal_recovery_scope")
                                  and scope.get("personal_review_ready") is True),
        "economic_restore_complete": status.get("economic_restore_complete") is True,
        "current_resources_required": scope.get("current_resources_required"),
        "recovery_proof": scope.get("recovery_proof"),
        "journal_durable": responsibilities.get("journal_durable"),
        "writer_instance_id": status.get("writer_instance_id"),
    }
    synced = (runtime.get("sync_ready") is True and risk.get("conflict") is not True
              and (not (watch_required or watch) or watch.get("trusted") is True))
    # Report the same current sync result even when a stop or an incomplete
    # recovery takes precedence in the account headline.
    summary["service_control"]["account_sync_ready"] = synced
    reason = status.get("stop_reason")
    # Funding reads share this function but cannot use the personal order exception.
    restricted = scope.get("recovery_basis") == "ORDER_RESERVES_RETAINED"
    if status.get("economic_restore_complete") is not True or restricted:
        review = {}
        summary["missing_evidence"], summary["recovery_conflicts"] = cli._recovery_evidence(
            lane, status.get("restore_epoch"), status.get("writer_instance_id"),
            **({"order_review": review} if hasattr(cli, "_order_review") else {}))
        if review:
            summary["service_control"]["order_review"] = review
    # Background checks do not resume the service. Once the original writer
    # confirms either scope, offer the existing explicit owner action only.
    complete = summary["service_control"]["economic_restore_complete"]
    scoped = (restricted and stop_binding is not None and hasattr(cli, "personal_order_scope")
              and cli.personal_order_scope(status))
    ready = summary["service_control"]["personal_review_ready"] if restricted else complete
    waiting = (stop_binding is not None and (scoped if restricted else complete)
               and status.get("stopped") is True and status.get("gateway_stopped") is True)
    review_state = scope.get("order_isolation") or {}
    if review_state and cli.shared_history_conflict(review_state):
        summary["service_control"]["personal_review_ready"] = False
        summary.update(service_status="needs_review", allowed_actions=[], detail="SHARED_HISTORY_CONFLICT")
    elif (waiting and status.get("send_control") == "AWAITING_SEND_GRANT" and not reason
            and type(status.get("restore_epoch")) is int and status["restore_epoch"] > 1):
        summary.update(service_status="stopped", allowed_actions=["resume"], detail="AWAITING_SEND_GRANT")
    elif not ready and not (waiting and scoped and status.get("send_control") == "PARENT_STOP"):
        summary["service_status"] = "needs_review"
        summary["detail"] = status.get("restore_reason") or "ECONOMIC_RESTORE_INCOMPLETE"
    elif (status.get("stopped") is True or status.get("gateway_stopped") is True
          or status.get("send_control") != "AUTHORIZED"):
        if isinstance(reason, str) and reason.startswith("maintenance-upgrade-"):
            summary["service_status"] = "maintenance_stopped"
            summary["allowed_actions"] = ["resume"]
            summary["detail"] = "MAINTENANCE_STOP"
        elif isinstance(reason, str) and "emergency" in reason.lower():
            summary["service_status"] = "emergency_stopped"
            summary["detail"] = "USER_EMERGENCY_STOP"
        else:
            summary["service_status"] = "stopped"
            summary["detail"] = "MANUAL_OR_UNDOCUMENTED_STOP"
    elif not synced:
        summary["service_status"] = "sync_unverified"
        summary["detail"] = runtime.get("sync_reason") or "ACCOUNT_SYNC_UNVERIFIED"
    else:
        summary["service_status"] = "available"
    return synced, status, responsibilities, risk, watch

def account_workspace(config, program):
    if not config or not Path(config).is_absolute():
        raise ValueError("Open Myrmeon from the installed desktop to load your saved settings")
    config = Path(config).resolve(strict=True)
    root = config / "personal"
    if root.resolve() != root or any((p / "operator-profile.json").exists()
                                     for p in (root, config, Path(program).resolve().parent)):
        raise ValueError("Profile mismatch. Open the original operator workspace")
    return root


class Operator:
    _service_summary = staticmethod(read_account_status)

    def __init__(self, root, program):
        self.root, self.program = Path(root).resolve(), Path(program).resolve()

    def check(self):
        # A sandbox/job owner can terminate all descendants. Manual execution
        # must be launched by the operator independently of an agent session.
        if os.name != "nt":
            raise ValueError("Operator isolation requires Windows")
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel.GetCurrentProcess.restype = ctypes.c_void_p
        kernel.IsProcessInJob.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.POINTER(ctypes.c_int)]
        in_job = ctypes.c_int()
        if not kernel.IsProcessInJob(kernel.GetCurrentProcess(), None, ctypes.byref(in_job)) or in_job.value:
            raise ValueError("Open Myrmeon from the operator Windows desktop outside an agent process job")
        policy_file = self.root / "operator-profile.json"
        if self.program != self.root / "program":
            raise ValueError("Launch the sealed program from the operator profile")
        paths = [self.root, policy_file, self.program,
                 self.program / "scripts/Myrmeon.py", self.program / "bin/myrmeon-control.exe",
                 self.program / "desktop/bridge/operator_live.py"]
        # Check the ACL before trusting policy contents or importing executable code.
        evidence = windows_security(paths)
        policy = json.loads(policy_file.read_text(encoding="utf-8-sig"))
        validate_security(policy, evidence)
        return policy

    def cli(self):
        spec = importlib.util.spec_from_file_location("myrmeon_operator_cli", self.program / "scripts/Myrmeon.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        module.PROGRAM = self.program
        return module

    def args(self, input_path, account, review=None, language="en"):
        return argparse.Namespace(config_root=self.root, input=input_path, account=account,
                                  pg_config=self.root / "pg.json", language=language, start=True,
                                  confirm=review, window=False, manual_operator=True)

    def stage_strategy(self, source, language, digest):
        """Native desktop picker only. Never execute a project or replace a reviewed file."""
        from hashlib import sha256
        self.check()
        ext = {"PYTHON": ".py", "RUST_PROCESS": ".exe"}.get(language)
        path = Path(source)
        if (not ext or not re.fullmatch(r"[0-9a-f]{64}", digest) or not path.is_absolute()
                or path.suffix.lower() != ext or not path.is_file() or path.resolve() != path):
            raise ValueError("Select the original file matching the declared strategy")
        limit = (4 if ext == ".py" else 64) << 20
        with path.open("rb") as f:
            data = f.read(limit + 1)
        if not data or len(data) > limit or sha256(data).hexdigest() != digest:
            raise ValueError("Strategy size or SHA-256 differs from the selected contract")
        if ext == ".exe" and not data.startswith(b"MZ"):
            raise ValueError("Expected a compiled Windows strategy")
        folder = self.root / "strategies"
        folder.mkdir(exist_ok=True)
        dest = folder / (digest + ext)
        if dest.resolve() != dest:
            raise ValueError("Unexpected strategy path")
        try:
            with dest.open("xb") as stream:
                stream.write(data)
        except FileExistsError:
            if dest.stat().st_size != len(data) or dest.read_bytes() != data:
                raise ValueError("Existing strategy differs. Review it separately")
        return {"imported": True, "digest": digest, "filename": path.name}

    def review(self, intent, account, language="en"):
        self.check()
        if language not in ("zh", "en"):
            raise ValueError("Unsupported review language")
        if not isinstance(intent, dict) or len(json.dumps(intent).encode()) > 500_000:
            raise ValueError("Expected one contract JSON object smaller than 500 KB")
        amount = intent.get("initial_allocation")
        intent, embedded_account = normalize_contract(intent)
        if embedded_account is not None and account is not None and embedded_account != account:
            raise ValueError("Account differs from the pasted contract")
        account = embedded_account if embedded_account is not None else account
        if account is not None and (not isinstance(account, str) or not re.fullmatch(r"[a-z0-9_-]{1,64}", account)):
            raise ValueError("Invalid account identity")
        identity = uuid4().hex
        folder = self.root / "manual-contracts"
        folder.mkdir(exist_ok=True)
        path = folder / (identity + ".json")
        cli = self.cli()
        cli.write(path, intent)
        args = self.args(path, account, language=language)
        # Desktop review may subscribe this exact ticket. It has no submission digest.
        args.prepare_ticket_market = intent.get("kind") == "SINGLE_EXECUTION"
        if (isinstance(self, PersonalOperator) and getattr(self, "bridge", None)
                and intent.get("kind") == "CONTINUOUS"):
            from contract_funding import attach
            attach(args, self.bridge, cli, identity, amount)
        result = cli.connect_live(args)
        if result.get("funding_required") or result.get("funding_pending"):
            return result
        if result.get("status") != "REVIEW_REQUIRED":
            raise ValueError("Existing contract requires its original recovery procedure")
        lane = Path(result["lane"]).resolve(strict=True)
        market = result.get("market_only") is True
        if market and (result["strategy"] != "personal-market" or result.get("personal") or result.get("execution_id")):
            raise ValueError("Invalid market preparation review")
        cli.write(folder / (identity + ".review.json"),
                  {"review": result["review_sha256"], "account": account, "language": language,
                   **({"market_only": True} if market else {}),
                   "lane": lane.relative_to(self.root).as_posix(), "strategy": result["strategy"], "book":result.get("book"),
                   "personal":result.get("personal")})
        return {"id": identity, "review_sha256": result["review_sha256"],
                **({"market_only": True} if market else {}),
                **_desk_stage(result),
                "summary": result["summary"], "account_only":result["strategy"]=="personal-account", "status": "REVIEW_REQUIRED"}

    def confirm(self, identity, digest):
        self.check()
        if not isinstance(identity, str) or not IDENTITY.fullmatch(identity):
            raise ValueError("Invalid contract identity")
        folder = self.root / "manual-contracts"
        recorded = json.loads((folder / (identity + ".review.json")).read_text(encoding="utf8"))
        if digest != recorded["review"] or recorded.get("replacement"):
            raise ValueError("The reviewed contract changed")
        receipt = folder / (identity + ".submitted.json")
        initial = _desk_stage(recorded).get("initial_funding")
        if initial and receipt.exists():
            done = folder / (identity + ".result.json")
            if done.exists():
                return {"status": self.cli().document(done)["status"], "id": identity}
        elif receipt.exists():
            raise ValueError("Already submitted. Inspect its existing receipt. Do not send again")
        # Persist the attempt before approval/start. Unknown outcomes are never retried.
        cli = self.cli()
        intent = cli.document(folder / (identity + ".json"))
        if intent.get("kind") == "SINGLE_EXECUTION":
            # Never reinterpret a static strategy review as a native order.
            if not (recorded.get("personal") or recorded.get("market_only")
                    or recorded["strategy"] == "personal-account"):
                raise ValueError(cli.REINITIALIZE_REQUIRED)
        elif intent.get("kind") == "CONTINUOUS":
            request = intent["strategy"]
            cli.verified_python_source(self.root, request.get("request", request))
        args = self.args(folder / (identity + ".json"), recorded["account"], digest, recorded.get("language","en"))
        args.reviewed_strategy = recorded["strategy"]
        args.reviewed_book = recorded.get("book") or {}
        if initial:
            from contract_funding import attach
            attach(args, self.bridge, cli, identity, None)
        def reject_domain():
            raise ValueError("Review purpose changed. Start a new review")

        if recorded.get("market_only") is True:
            # No submission marker, even on timeout. Separate exclusive claim
            # also prevents a second bridge process from reusing this approval.
            marker = folder / (identity + ".market.json")
            if recorded["strategy"] != "personal-market" or marker.exists():
                raise ValueError("Market review unavailable. Start a new review")
            args.begin_submission = reject_domain
            cli.write(marker, {"review_sha256": digest})
            started = folder / (identity + ".market-started.json")
            args.begin_market_preparation = lambda: cli.write(started, {"review_sha256": digest})
            result = cli.connect_live(args)
            if (not started.exists() or result.get("market_only") is not True
                    or result.get("review_sha256") != digest or result.get("execution_id")
                    or result.get("status") not in ("MARKET_CHECKING", "MARKET_JOURNAL",
                                                   "MARKET_SUBSCRIBED", "MARKET_PENDING")):
                raise ValueError("Market preparation outcome unverified")
            outcome = {"id": identity, "market_only": True, "status": result["status"],
                       "request_id": result.get("request_id")}
            cli.write(folder / (identity + ".market-result.json"), outcome)
            return outcome
        args.begin_market_preparation = reject_domain
        # The owner lock protects preflight. Exclusive creation precedes the first
        # mutating command, so ambiguous replies cannot turn into automatic retries.
        args.begin_submission = lambda: cli.write(receipt, {"state":"SUBMISSION_PENDING","review_sha256":digest})
        try:
            result = cli.connect_live(args)
        except ValueError as exc:
            if not receipt.exists():
                raise ValueError("PREFLIGHT_NOT_SUBMITTED · " + str(exc)) from exc
            partial = getattr(exc, "book_result", None)
            if partial and partial["contract"] == (recorded.get("book") or {}).get("contract"):
                cli.write(folder / (identity + ".result.json"), partial)
            raise
        # An unanswered renewal may already be durable. Keep the original
        # pointer and let the funding attempt resolve by exact STATUS only.
        if initial and result["status"] in {"FUNDING_PENDING", "POSITION_RENEWAL_UNVERIFIED",
                                            "POSITION_RENEWAL_TIMEOUT"}:
            return {"status": result["status"], "id": identity}
        cli.write(folder / (identity + ".result.json"), result)
        return {"status": result["status"], "id": identity,
                "execution_id": result.get("execution_id"), "pid": result.get("pid")}


    def submitted(self):
        self.check()
        folder = self.root / "manual-contracts"
        rows = []
        for marker in folder.glob("*.submitted.json"):
            identity = marker.name.split(".")[0]
            if not IDENTITY.fullmatch(identity):
                continue
            review, result = {}, {}
            try:
                review = json.loads((folder / (identity + ".review.json")).read_text(encoding="utf8"))
                if review.get("market_only") is True:
                    continue
                label = review["strategy"]
                state = "SUBMISSION_UNKNOWN"
                receipt = folder / (identity + ".result.json")
                if receipt.is_file():
                    result = json.loads(receipt.read_text(encoding="utf8"))
                    state = result["status"]
            except (OSError, ValueError, KeyError):
                label, state = "?", "RECEIPT_UNAVAILABLE"
            row = dict(id=identity, strategy=label, submitted=marker.stat().st_mtime, receipt=state, **_desk_stage(review))
            try:
                intent = json.loads((folder / (identity + ".json")).read_text(encoding="utf8"))
            except (OSError, ValueError):
                intent = {}
            if isinstance(review, dict) and isinstance(intent, dict):
                book = review.get("book") if isinstance(review.get("book"), dict) else {}
                funding = book.get("funding") if isinstance(book.get("funding"), dict) else {}
                execution = intent.get("execution") if isinstance(intent.get("execution"), dict) else {}
                strategy = intent.get("strategy") if isinstance(intent.get("strategy"), dict) else {}
                scope = strategy.get("execution_scope") if isinstance(strategy.get("execution_scope"), dict) else {}
                market = execution.get("market") if isinstance(execution.get("market"), dict) else {}
                validity = intent.get("validity") if isinstance(intent.get("validity"), dict) else {}
                expiry = intent.get("expires_at") or validity.get("expires_at")
                fields = {
                    "account": review.get("account"),
                    "contract_id": book.get("contract"),
                    "allocation_id": funding.get("allocation_id"),
                    "kind": intent.get("kind"),
                    "venue": execution.get("venue") or scope.get("venue"),
                    "product": execution.get("product") or scope.get("product"),
                    "instrument": execution.get("instrument") or scope.get("instrument") or book.get("instrument"),
                    "market": (market.get("question") or market.get("slug") or market.get("id")
                               or execution.get("instrument") or scope.get("instrument")),
                    "outcome": execution.get("outcome") or intent.get("outcome"),
                    "expires_at": expiry,
                }
                row.update({key: value for key, value in fields.items()
                            if isinstance(value, str) and value})
                if intent.get("kind") == "CONTINUOUS" and state == "CONTRACT_COMMITTED":
                    binding = _order_binding(folder, identity, review, result)
                    if binding:
                        row.update(binding)
            rows.append(row)
        return sorted(rows, key=lambda r: r["submitted"], reverse=True)

    def manage(self, params):
        action = params.get("operation")
        # One budget for catalogue, binding, recovery and the final status.
        # Leave time for transport within the desktop's 120 second request.
        deadline = time.monotonic()+112 if action in ("RESUME_ACCOUNT", "RESUME_OWNER") else None
        self.check()
        if action == "ACCOUNT_TRADING":
            owner = params.get("id")
            if (not isinstance(self, PersonalOperator) or set(params) != {"operation","id","revision","enabled"}
                    or not isinstance(owner,str) or not re.fullmatch(r"[a-z0-9_-]{1,64}",owner)
                    or params["enabled"] not in ("true","false")):
                raise ValueError("Invalid account permission")
            cli = self.cli()
            rows = cli.native("myrmeon-control","credentials","status")["accounts"]
            row, = [a for a in rows if a["account_id"] == owner and a["environment"] == "LIVE"
                    and a["state"] == "CONFIGURED" and str(a["revision"]) == params["revision"]]
            return {"trading_authorized":cli.trading_permission(self.root, row, enabled=params["enabled"]=="true")}
        if action == "RESUME_ACCOUNT":
            if set(params) != {"id","operation"}:
                raise ValueError("Invalid account recovery request")
            return self.resume_account(params["id"], deadline=deadline)
        if action in ("WITHDRAW", "CANCEL") and "account" in params and "request_id" in params:
            expected = {"account", "request_id", "operation"}
            if action == "CANCEL":
                expected |= {"order", "order_revision"}
            if set(params) != expected:
                raise ValueError("Invalid account order action fields")
            return self.account_order_action(params)
        identity = params.get("id")
        if not isinstance(identity, str) or not IDENTITY.fullmatch(identity):
            raise ValueError("Invalid operator reference")
        if action == "HISTORY":
            section, offset = params.get("section"), params.get("offset")
            if (set(params) != {"id","operation","section","offset"} or section not in ("orders","fills","decisions")
                    or not isinstance(offset,str) or not re.fullmatch(r"[0-9]{1,9}",offset)):
                raise ValueError("Invalid history request")
            params = {"id":identity, "operation":action}
        fields = {"WITHDRAW":{"revision"},"RESUME_OWNER":set(), "STOP_STRATEGY":{"revision"}, "STATUS": set(), "BOOK_STATUS": set(), "REDUCE_ONLY": {"revision"}, "CLOSE_AND_STOP": {"revision"},
                  "HISTORY": set(),
                  "CANCEL": {"revision", "order", "order_revision"}, "EMERGENCY_STOP": set()}
        if action not in fields:
            raise ValueError("Unknown operator action")
        required = fields[action]
        if action == "EMERGENCY_STOP" and "revision" in params:
            required = {"revision"}
        if action == "STATUS" and "order" in params:
            required = {"order"}
        guarded = action == "CLOSE_AND_STOP" and params.get("group_guard") == "durable_reduction"
        keys = required | {"id", "operation"} | ({"group_guard"} if guarded else set())
        if set(params) != keys or any(
                not isinstance(params[k], str) or not re.fullmatch("[0-9a-f]{64}", params[k]) for k in required):
            raise ValueError("Invalid operator command fields")
        folder = self.root / "manual-contracts"
        cli = self.cli()
        recorded = cli.document(folder / (identity + ".review.json"))
        attempt = cli.document(folder / (identity + ".submitted.json"))
        intent = cli.document(folder / (identity + ".json"))
        relative = recorded.get("lane", "")
        if not re.fullmatch(r"live/owner-[a-z0-9_-]{1,64}/[a-f0-9]{24}", relative):
            raise ValueError("No private contract binding. Use the original owner")
        lane = (self.root / relative).resolve(strict=True)
        if lane != self.root / relative or recorded.get("replacement"):
            raise ValueError("Original receipt does not identify a current account")
        service = cli.document(lane/"service.json")
        # Only a registered Manual account may answer an order or funding receipt.
        # Static strategy receipts retain their independent grant verification below.
        desk = _desk_stage(recorded)
        activation = recorded.get("strategy") == "personal-account"
        if activation or recorded.get("personal") or desk:
            if action == "RESUME_OWNER":
                raise ValueError("请从交易账户栏恢复。 / Resume from the registered account.")
            if self._current_lane(cli, service["domain"]["account"]) != lane:
                raise ValueError("Receipt is outside the registered account")
        elif (intent.get("kind") != "CONTINUOUS" or
              isinstance(self, PersonalOperator) and service["domain"]["product"] != "PERP"):
            raise ValueError(cli.REINITIALIZE_REQUIRED)
        book = recorded.get("book")
        if activation:
            inspection = cli.document(lane/"live-review.json")["lane"]
            pin = ["personal-account/1",inspection["lane_sha256"],True,intent]
            if (attempt.get("review_sha256")!=recorded["review"]
                    or cli.personal_fingerprint(lane,pin)!=recorded["review"] or action != "STATUS"):
                raise ValueError("Account activation record unavailable")
            snapshot = cli.native("myrmeon-control","--config",str(lane/"control.json"),"--action","status")
            domain = service["domain"]
            return dict(id=identity,revision=recorded["review"],account=domain["account"],strategy="personal-account",
                        venue=domain["venue"],instrument=domain["instrument"],orders=[],continuous=False,
                        account_activation=snapshot.get("send_control") or "UNKNOWN")
        if recorded.get("personal"):
            binding = recorded["personal"]
            terms = binding["terms"]
            request_id = terms["request_id"]
            pin = ["personal-order/1",terms,binding["digest"],intent]
            if (intent.get("kind") != "SINGLE_EXECUTION" or recorded["strategy"] != "personal-order"
                    or attempt.get("review_sha256") != recorded["review"]
                    or cli.personal_fingerprint(lane,pin) != recorded["review"]
                    or intent["execution_id"] != request_id):
                raise ValueError("Personal request binding changed")
            if action=="HISTORY":
                if section == "fills":
                    raise ValueError("Personal request history does not provide a fills page")
                status = self.manage(dict(id=identity,operation="STATUS"))
                if section == "orders" and status["orders"] is None:
                    raise ValueError("Personal order history is unavailable")
                rows = [] if section=="decisions" or int(offset) else [
                    dict(o,qty=o.get("quantity"),filled_qty=o.get("filled"),
                         native_order={key:o.get(key) for key in ("time_in_force","order_type")})
                    for o in status["orders"]]
                return dict(id=identity,data=rows,offset=int(offset),next_offset=None,total=None,execution_metrics=None)
            if action not in ("STATUS","WITHDRAW","CANCEL"):
                raise ValueError("Unsupported personal order action")
            extra = {}
            if action != "STATUS":
                before = self.manage(dict(id=identity,operation="STATUS"))
                if params["revision"] != before["revision"]:
                    raise ValueError("Stale personal order snapshot")
                if action == "WITHDRAW" and not before["personal"]["withdraw"]:
                    raise ValueError("Request can no longer be withdrawn")
                if action == "CANCEL":
                    extra = {k:params[k] for k in ("order","order_revision")}
                    if not any(o["id"]==extra["order"] and o["revision"]==extra["order_revision"]
                               and o["cancelable"] for o in (before["orders"] or [])):
                        raise ValueError("Stale cancellation request")
            response = cli.personal_control(lane,action,request_id,**extra)
            if action != "STATUS":
                return self.manage(dict(id=identity,operation="STATUS"))
            # A losing concurrent submission can leave its own attempt marker.
            # Never let that receipt display, withdraw or cancel the winner.
            if response.get("review_sha256") != binding["digest"]:
                raise ValueError("Personal receipt does not match the original order")
            order = terms["order"]
            personal = {k:response.get(k) for k in ("request_id","request","phase","state","reason","detail","order","write","liability","journal_sequence")}
            personal["withdraw"] = any(a in ("WITHDRAW","WITHDRAW_REQUEST") for a in response.get("actions") or [])
            rows = response.get("orders")
            if rows is not None and not isinstance(rows, list):
                raise ValueError("Invalid personal order snapshot")
            # Global journal progress must not invalidate an otherwise unchanged order.
            revision = sha256(json.dumps([{k:v for k,v in personal.items() if k!="journal_sequence"},rows],sort_keys=True).encode()).hexdigest()
            return dict(id=identity,revision=revision,account=terms["account_scope"],strategy="personal-order",
                        instrument=order["instrument"],venue=order["venue"],product=order["product"],
                        outcome=intent.get("outcome",""),expires_at=intent["expires_at"],personal=personal,
                        orders=rows,orders_state=response.get("order") or response.get("request"),
                        economic_state=response.get("liability"),continuous=False,
                        restored=response.get("restored") is True)
        if action == "WITHDRAW":
            raise ValueError("Expected a personal order")
        if desk and (not isinstance(self,PersonalOperator) or intent["kind"]!="CONTINUOUS"):
            raise ValueError("Use the original personal funding receipt")
        pinned = cli.desk_contract_binding(lane,intent) if desk else cli.connection_id(lane,intent,True)
        if book:
            pinned = sha256(json.dumps([pinned,book],sort_keys=True).encode()).hexdigest()
        if attempt.get("review_sha256") != recorded["review"] or pinned != recorded["review"]:
            raise ValueError("Existing operator configuration changed. Verify the original receipt")
        if desk.get("initial_funding"):
            from contract_funding import activation_record
            book, pinned = activation_record(cli, folder, identity, book, cli.desk_contract_binding(lane,intent))
        if desk:
            cli._desk_source(service)
        else:
            grant = cli.static_operator_grant(service)
        contract = service["execution_risk"]["manual_operator"]
        if book:
            contract=book["contract"]
            if book["strategy"]!=recorded["strategy"]:
                raise ValueError("Book changed")
        elif grant["authorization_ref"] != contract or grant["strategy_id"] != recorded["strategy"]:
            raise ValueError("Operator grant changed")
        if action == "BOOK_STATUS":
            if not book or "activation_sha256" not in book:
                raise ValueError("No staged book review")
            return dict(id=identity, **cli.book_status(lane,service,book,pinned))
        if action == "RESUME_OWNER":
            if isinstance(self, PersonalOperator):
                # The ordinary desktop only has static contracts for fixed USD-M books.
                # Reconcile the registered service without restarting a strategy Worker.
                current, account = self._registration(cli, service["domain"]["account"], deadline)
                if (current != lane or account.get("live_enabled") is not True or service.get("mode") != "LIVE"
                        or cli._desk_digest(service) != account.get("approved_lane_sha256")
                        or not service.get("recovery")
                        or service["domain"].get("margin_policy") != "FIXED_USDM_BOOKS_V1"):
                    raise ValueError("Static contract outside the registered account")
            cli.resume_owner(lane,deadline=deadline)
            action = "STATUS"
        if action == "STOP_STRATEGY":
            before = self.manage(dict(id=identity,operation="STATUS"))
            strategy = recorded["strategy"]
            if (before.get("revision") != params["revision"] or before.get("restored") is not True
                    or before.get("strategy") != strategy or before.get("contract") != contract
                    or before.get("additional_book") != bool(book)):
                raise ValueError("Refresh the original contract")
            reason = "manual strategy stop"
            args = ("myrmeon-control", "--config", str(lane / "control.json"), "--action", "stop",
                    "--strategy", strategy)
            if book:
                generation = before.get("capital_stop_generation")
                if (type(generation) is not int or generation <= 0
                        or type(book.get("generation")) is not int or book["generation"] != generation):
                    raise ValueError("The original contract generation is no longer current")
                digest = before.get("capital_stop_target")
                if not isinstance(digest, str) or not re.fullmatch("[0-9a-f]{64}", digest):
                    raise ValueError("Missing or invalid capital stop target. Refresh the original contract")
                request = {"schema": "myrmeon-capital-stop/1", "target_digest": digest}
                # A refreshed revision can still refer to the same stop after a lost reply.
                key = json.dumps([identity, contract, strategy, reason, request],
                                 sort_keys=True, separators=(",", ":"))
                command = sha256(key.encode()).hexdigest()
                with cli.TemporaryDirectory(dir=folder) as scratch:
                    target = Path(scratch) / "stop.json"
                    cli.write(target, request)
                    ack = cli.native(*args, "--command-id", command, "--reason", reason,
                                     "--request", str(target))
            else:
                generation = None
                command = uuid4().hex
                ack = cli.native(*args, "--command-id", command, "--reason", reason)
            # A subsequent STATUS is an independent observation. Return the scoped
            # receipt first, even when a later read cannot reach the owner.
            received = str(time.time_ns())
            domain = service["domain"]
            evidence = ack.get("stop_record") if isinstance(ack, dict) else None
            if (not isinstance(evidence, dict) or evidence.get("schema") != "myrmeon-gateway-stop/1"
                    or evidence.get("target") != "STRATEGY" or evidence.get("strategy_tag") != strategy
                    or evidence.get("reason") != reason or evidence.get("command_id") != command
                    or ack.get("type") != "STOP_ACK" or ack.get("command_id") != command
                    or ack.get("mode") != service["mode"] or ack.get("reason") != reason
                    or ack.get("scope") != f"{domain['venue']}-{domain['instrument']}"
                    or ack.get("strategy") != strategy or ack.get("status") != "STOPPED"
                    or ack.get("durable_ack") is not True or type(ack.get("replayed", False)) is not bool
                    or ack.get("memory_gate_closed") is not True or ack.get("strategy_stopped") is not True):
                raise ValueError("Durable strategy stop not confirmed. Check orders")
            return dict(schema="myrmeon-strategy-stop-receipt/1", id=identity,
                        account=domain["account"], strategy=strategy, contract=contract,
                        revision=params["revision"], command_id=command, received_at_ns=received,
                        target="CAPITAL_CONTRACT" if book else "STRATEGY_TAG", generation=generation,
                        durable_ack=True, replayed=ack.get("replayed", False))
        if action == "HISTORY":
            static_binding = None
            if book and not desk and isinstance(self, PersonalOperator) and service["domain"]["product"] == "PERP":
                if (service["domain"].get("margin_policy") != "FIXED_USDM_BOOKS_V1"
                        or recorded["account"] != service["domain"]["account"]
                        or intent["kind"] != "CONTINUOUS"):
                    raise ValueError("Perpetual history outside the original service")
                static_binding = _perp_order_binding(lane, recorded)
                current, _ = self._registration(cli, recorded["account"], deadline)
                if current != lane:
                    raise ValueError("Perpetual receipt is outside the registered account")
            selector = [contract] if book else []
            result = cli.native("myrmeon-control","history-live",str(lane),section,offset,"25",*selector,timeout=90)
            if (result.get("mode") not in ("LIVE","LIVE_CONTROLLED") or result.get("section") != section
                    or result.get("lane_id") != lane.name or result.get("strategy_id") != recorded["strategy"]
                    or result.get("account") != service["domain"]["account"] or result.get("source") != "journal"
                    or not isinstance(result.get("data"),list)):
                raise ValueError("History binding mismatch")
            scope = result.get("order_scope")
            selected = result.get("contract_id")
            if (selected is not None and (not book or selected != contract)
                    or scope is not None and (
                        (book and (scope != "LIVE_CONTRACT" or selected != contract))
                        or (not book and scope not in ("LIVE_STRATEGY", "LIVE_MANUAL_BOOK")))):
                raise ValueError("History scope mismatch")
            # Never infer a full-scope count from the page or its continuation.
            metrics = result.get("execution_metrics") if scope and section != "decisions" else None
            if metrics is not None:
                if not isinstance(metrics, dict):
                    raise ValueError("Invalid execution metrics")
                metrics = {key: metrics[key] for key in (
                    "orders", "fills", "unresolved_orders", "unknown_orders", "failed_orders",
                    "partially_filled_orders") if key in metrics}
                if any(type(n) is not int or n < 0 for n in metrics.values() if n is not None):
                    raise ValueError("Invalid execution count")
                prefix, digest = result.get("durable_prefix"), result.get("durable_digest")
                stream = result.get("journal_stream")
                if not (result.get("coverage") == "LANE_JOURNAL_STREAM"
                        and isinstance(stream, str) and stream.strip()
                        and type(prefix) is int and prefix > 0
                        and isinstance(digest, str) and re.fullmatch("[0-9a-f]{64}", digest)):
                    metrics = None
            end = int(offset) + len(result["data"])
            continuation = result.get("next_offset")
            if continuation is not None and (type(continuation) is not int
                    or continuation != end or not result["data"]):
                raise ValueError("Invalid history continuation")
            total = (metrics or {}).get(section)
            if total is not None and ((result["data"] and end > total)
                    or (continuation is not None) != (end < total)):
                raise ValueError("Inconsistent history total")
            evidence = {key: result[key] for key in (
                "section", "source", "coverage", "journal_stream", "strategy_version",
                "durable_prefix", "durable_digest", "financial_revision", "observed_at_ns",
                "contract_id", "order_scope") if key in result}
            data = result["data"]
            if desk or static_binding:
                # This book has passed the original review and activation checks above.
                # Decisions are scoped by contract_id, without an order_scope field.
                if (result.get("account") != recorded.get("account") or selected != contract
                        or result["mode"] != service["mode"] or result.get("status") != "HISTORICAL"
                        or len(data) > 25 or any(not isinstance(row, dict) for row in data)
                        or (continuation is not None and len(data) != 25)):
                    raise ValueError("Contract history binding mismatch")
                evidence.update(account=result["account"], strategy_id=result["strategy_id"])
                evidence.update(static_binding or dict(allocation_id=book["funding"]["allocation_id"],
                                                       order_binding=_active_book_binding(result["lane_id"], book)))
                if "contract_economics" in result:
                    economics = result["contract_economics"]
                    owner = dict(evidence["order_binding"], strategy_id=evidence["strategy_id"],
                                 allocation_id=evidence["allocation_id"], execution_id=None)
                    del owner["lane_id"]
                    binding = economics.get("binding") if isinstance(economics, dict) else None
                    product = service["domain"].get("product")
                    if (section != "orders" or scope != "LIVE_CONTRACT" or total is None
                            or product not in ("SPOT", "PREDICTION_CLAIM", "PERP")
                            or not isinstance(economics, dict) or economics.get("product", "SPOT") != product
                            or ("perpetual" in economics) != (product == "PERP")
                        or ("funding" in economics and (product != "PERP" or not isinstance(economics["funding"], dict)))
                        or ("redemption" in economics and (product != "PREDICTION_CLAIM"
                                                           or not isinstance(economics["redemption"], dict)))
                            or binding != owner or type(binding["generation"]) is not int
                            or type(binding["grant_generation"]) is not int):
                        raise ValueError("Contract settlement binding mismatch")
                    evidence["contract_economics"] = economics
                # Nanosecond timestamps exceed JavaScript's exact integer range.
                data = [{key: str(value) if key.endswith("_ns") and type(value) is int else value
                         for key, value in row.items()} for row in data]
            return dict(id=identity, data=data, offset=int(offset),
                        next_offset=continuation, total=total,
                        execution_metrics=metrics, **evidence)
        request = {"operation": action, "contract": contract, **{k: params[k] for k in required}}
        if guarded:
            request["group_guard"] = "durable_reduction"
        cmd = uuid4().hex
        target = folder / (identity + "." + cmd + ".command.json")
        if action != "STATUS":
            cli.write(target, request)
        with cli.TemporaryDirectory(dir=folder) as scratch:
            if action == "STATUS":
                target = Path(scratch) / "status.json"
                cli.write(target, request)
            reply = cli.native("myrmeon-control", "--config", str(lane / "control.json"),
                               "--action", "operator-contract", "--request", str(target),
                               "--command-id", cmd, timeout=12 if deadline is None else _remaining_timeout(deadline,12))
        if action != "STATUS":
            cli.write(folder / (identity + "." + cmd + ".reply.json"), reply)
        if reply.get("status") != "OK" or reply.get("contract") != contract or reply.get("strategy") != recorded["strategy"]:
            raise ValueError(reply.get("reason", "Unverified operator reply. Refresh status"))
        return {**reply, "id": identity, "account": service["domain"]["account"],
                "additional_book":bool(book),"continuous":True,
                "instrument": reply.get("instrument") or (book or {}).get("instrument") or service["domain"]["instrument"], "outcome": intent.get("outcome",service["domain"]["product"]),
                "expires_at": intent["expires_at"]}

    @staticmethod
    def _service(cli, lane, account):
        service = cli.document(lane / "service.json")
        # Pin the second read to the registration just verified by registered_lane.
        if (account.get("live_enabled") is not True or service.get("mode") != "LIVE"
                or not cli.manual_authority(service) or service.get("execution_authorizations") != []
                or cli._desk_digest(service) != account.get("approved_lane_sha256")):
            raise ValueError("Binding scope or credential revision differs")
        return service

    def accounts(self):
        """Read-only projection for the single current account card. Never resumes or sends."""
        cli = self.cli()
        catalogue = cli.native("myrmeon-control", "credentials", "status", timeout=10)
        rows = []
        for account in catalogue.get("accounts", []):
            if not isinstance(account, dict):
                continue
            account_id = account.get("account_id")
            if not isinstance(account_id, str) or not re.fullmatch(r"[a-z0-9_-]{1,64}", account_id):
                continue
            summary = {
                "account_id": account_id,
                "alias": account_id,
                "venue": account.get("venue"),
                "product": account.get("product"),
                "environment": account.get("environment"),
                "credential_revision": account.get("revision"),
                "credential_state": account.get("state"),
                "service_status": "not_enabled",
                "allowed_actions": [],
                "detail": None,
                "last_sync_at_ns": None,
                "service_control": None,
            }
            rows.append(summary)
            if account.get("environment") != "LIVE" or account.get("state") != "CONFIGURED":
                summary["detail"] = "CREDENTIAL_NOT_CONFIGURED"
                continue
            try:
                lane = cli.registered_lane(self.root, account)
            except (OSError, ValueError, KeyError, TypeError) as error:
                summary["service_status"] = "needs_repair" if account.get("live_enabled") else "not_enabled"
                summary["detail"] = ("REINITIALIZE_REQUIRED" if str(error).startswith("REINITIALIZE_REQUIRED")
                                     else "BINDING_NOT_UNIQUE_OR_UNREADABLE")
                if summary["detail"] == "REINITIALIZE_REQUIRED":
                    summary["database_issue"] = cli.local_database_issue(self.root, account)
                continue
            if lane is None:
                summary["service_status"] = "needs_repair" if account.get("live_enabled") else "not_enabled"
                if isinstance(self, PersonalOperator) and not account.get("live_enabled"):
                    summary["trading_authorized"] = cli.trading_permission(self.root, account)
                continue
            try:
                service = self._service(cli, lane, account)
            except (OSError, ValueError, TypeError):
                summary["service_status"] = "needs_repair"
                summary["detail"] = "BINDING_SCOPE_OR_REVISION_DIFFERS"
                continue
            limits = service.get("limits") or {}
            evidence = cli.account_limit_evidence(service)
            claims = []
            for claim in (service.get("venue") or {}).get("claims") or []:
                if isinstance(claim, dict) and isinstance(claim.get("market"), dict):
                    claims.append({key: claim.get(key) for key in
                                   ("market", "asset_id", "tick_size", "fee_upper_bps")})
            summary["ticket_defaults"] = {
                "venue": service.get("domain", {}).get("venue"),
                "product": service.get("domain", {}).get("product"),
                "base": service.get("base"),
                "quote": service.get("quote"),
                "instrument": service.get("domain", {}).get("instrument"),
                "capital": (service.get("capital") or {}).get("cap"),
                "max_order": limits.get("max_order_notional"),
                "max_position_notional": limits.get("max_position_notional"),
                "max_account_position_notional": limits.get("max_account_position_notional"),
                "min_order_notional": limits.get("min_order_notional"),
                "max_in_flight_notional": limits.get("max_in_flight_notional"),
                "max_open_orders": evidence["max_open_orders"]["value"],
                "price_band_bps": limits.get("price_band_bps"),
                "fee_upper_bps": service.get("fee_bps"),
                "initial_margin_bps": (service.get("perp") or {}).get("initial_margin_bps"),
                "maintenance_margin_bps": (service.get("perp") or {}).get("maintenance_margin_bps"),
                "sources": {key: row["source"] for key, row in evidence.items()},
                "limit_evidence": evidence,
                "claims": claims,
            }
            watch_required = service.get("execution_risk", {}).get("account_watch") is True
            # A candidate can be proposed for native review. This says nothing
            # about registration, ownership, venue rules or current market data.
            defaults = summary["ticket_defaults"]
            defaults["spot_pair_scope"] = (
                watch_required
                and account.get("venue") == defaults["venue"] == "binance"
                and account.get("product") == defaults["product"] == "SPOT"
                and (service.get("account_policy") or {}).get("schema") == "personal-policy/1"
                and all(isinstance(asset, str) and re.fullmatch("[A-Z0-9]{1,20}", asset)
                        for asset in (defaults["base"], defaults["quote"]))
                and defaults["instrument"] == defaults["base"] + defaults["quote"]
                and defaults["base"] != defaults["quote"])
            try:
                binding = _stop_binding(cli, lane, service)
            except (OSError, ValueError, KeyError, TypeError):
                # Never project a response from a substituted control endpoint.
                if (lane / "control.json").exists():
                    summary.update(service_status="needs_repair", detail="CONTROL_BINDING_DIFFERS")
                    continue
                binding = None
            result = self._service_summary(cli, lane, watch_required, summary, stop_binding=binding)
            if binding is not None:
                writer = _stop_writer(result[1], binding) if result else None
                summary["stop_registration"] = account["registered_lane_sha256"]
                summary["stop_target"] = _stop_target(cli, service, writer)
            if summary["service_status"] in {"offline", "control_unavailable"}:
                summary["database_issue"] = cli.local_database_issue(self.root, account)
            if summary["service_control"] is None:
                continue
            defaults["spot_pair_review"] = defaults["spot_pair_scope"] and summary["service_status"] == "available"
            if summary["allowed_actions"] and summary["service_status"] == "available":
                summary["allowed_actions"] = []
        return {"schema": "myrmeon-personal-accounts/1", "accounts": sorted(rows, key=lambda r: r["account_id"])}

    def _registration(self, cli, account_id, deadline):
        if not isinstance(account_id, str) or not re.fullmatch(r"[a-z0-9_-]{1,64}", account_id):
            raise ValueError("Invalid account identity")
        timeout = _remaining_timeout(deadline,10) if deadline is not None else 10
        catalogue = cli.native("myrmeon-control", "credentials", "status", timeout=timeout)
        matches = [row for row in catalogue.get("accounts", [])
                   if isinstance(row, dict) and row.get("account_id") == account_id]
        if len(matches) != 1:
            raise ValueError("Account not found")
        account, = matches
        lane = cli.registered_lane(self.root, account)
        if lane is None:
            raise ValueError("Current account binding unavailable")
        return lane, account

    def _current_lane(self, cli, account_id, *, deadline=None):
        lane, account = self._registration(cli, account_id, deadline)
        self._service(cli, lane, account)
        return lane

    def refresh_account(self, account_id):
        """Queue one observation on the registered writer, without starting a process or changing authority."""
        cli = self.cli()
        lane, account = self._registration(cli, account_id, time.monotonic() + 10)
        service = self._service(cli, lane, account)
        binding = _stop_binding(cli, lane, service)
        args = ("myrmeon-control", "--config", str(lane / "control.json"), "--action")
        status = cli.native(*args, "status", timeout=3)
        writer = _stop_writer(status, binding)
        if not writer or status.get("type") != "STATUS_REPORT" or binding.get("account_id") != account_id:
            return {"state": "unavailable"}
        reply = cli.native(*args, "account-refresh", "--command-id", writer["writer_instance_id"], timeout=3)
        ticket = reply.get("refresh_ticket")
        if (reply.get("type") != "STATUS_REPORT" or _stop_writer(reply, binding) != writer
                or type(ticket) is not int or ticket < 1
                or status.get("restore_epoch") != reply.get("restore_epoch")):
            return {"state": "unavailable"}
        result = {"state": "queued", "writer": writer["writer_instance_id"], "ticket": ticket,
                  "revision": account["revision"], "epoch": reply["restore_epoch"]}
        before = cli.personal_recovery_scope(status).get("order_isolation")
        if before:
            result["review_before"] = before
        return result

    def resume_account(self, account_id, *, deadline=None):
        """Explicit recovery for the verified current account, never receipt authority."""
        if deadline is None:
            deadline = time.monotonic()+112
        cli = self.cli()
        try:
            lane = self._current_lane(cli, account_id, deadline=deadline)
        except (subprocess.TimeoutExpired, TimeoutError) as error:
            raise cli.control_query_fault(error) from error
        status = cli.resume_personal_account(lane, deadline=deadline)
        scope = cli.personal_recovery_scope(status) if hasattr(cli, "personal_recovery_scope") else {}
        return {"schema": "myrmeon-personal-resume/1", "account_id": account_id, "status": "OK", **scope}

    def account_stop(self, account, target, command_id):
        """Dispatch one owner STOP. Never call stop_lane's cached-receipt path."""
        self.check()
        if ("MYRMEON_AGENT_CONTROL" in os.environ or not isinstance(command_id, str)
                or not IDENTITY.fullmatch(command_id) or not isinstance(target, str) or len(target) > 2048):
            raise ValueError("Invalid account STOP request")
        cli = self.cli()
        lane, row = self._registration(cli, account, None)
        if row.get("environment") != "LIVE" or row.get("state") != "CONFIGURED":
            raise ValueError("Expected a configured live account")
        service = self._service(cli, lane, row)
        binding = _stop_binding(cli, lane, service)
        token = json.loads(target)
        if (not isinstance(token, list) or len(token) != 2
                or target != _stop_target(cli, service, token[1])):
            raise ValueError("Account STOP target changed")
        writer = token[1]
        if writer is not None and (not isinstance(writer, dict)
                or set(writer) != {"writer_instance_id", "boot_namespace", "writer_epoch"}):
            raise ValueError("Invalid account STOP writer")
        response = dict(account_id=account, command_id=command_id,
                        registration=row["registered_lane_sha256"], evidence=None)
        try:
            reply = cli.native("myrmeon-control", "--config", str(lane / "control.json"),
                               "--action", "stop", "--reason", ACCOUNT_STOP, "--command-id", command_id,
                               "--account-stop-binding", json.dumps({**binding, **(writer or {})}),
                               timeout=12)
        except (OSError, ValueError, subprocess.SubprocessError):
            return response
        observed = _stop_writer(reply, binding)
        if (observed is None or writer is not None and observed != writer
                or reply.get("type") != "STOP_ACK" or reply.get("status") not in ("STOPPED", "DEGRADED")
                or reply.get("command_id") != command_id or reply.get("reason") != ACCOUNT_STOP
                or reply.get("strategy") is not None or reply.get("idempotent_replay")
                or reply.get("memory_gate_closed") is not True or reply.get("gateway_stopped") is not True
                or type(reply.get("durable_ack")) is not bool
                or reply["durable_ack"] != (reply["status"] == "STOPPED")):
            return response
        response["evidence"] = _stop_evidence(reply, ack=True)
        return response

    def account_order_action(self, params):
        """Revoke/cancel an original service request identified by account and request id."""
        cli = self.cli()
        account_id = params["account"]
        request_id = params["request_id"]
        action = params["operation"]
        if not isinstance(request_id, str) or not re.fullmatch(r"[A-Za-z0-9_.:-]{1,128}", request_id):
            raise ValueError("Invalid original request identity")
        lane = self._current_lane(cli, account_id)
        extra = {}
        if action == "CANCEL":
            for field in ("order", "order_revision"):
                if not isinstance(params.get(field), str) or not re.fullmatch(r"[0-9a-f]{64}", params[field]):
                    raise ValueError("Invalid original order identity")
                extra[field] = params[field]
        return cli.personal_control(lane, action, request_id, **extra)

    def activity(self, account_id, cursor=None, limit=25):
        """Read-only account-scoped page from the service's personal request/order index."""
        if not isinstance(account_id, str) or not re.fullmatch(r"[a-z0-9_-]{1,64}", account_id):
            raise ValueError("Invalid account identity")
        if type(limit) is not int or not 1 <= limit <= 50:
            raise ValueError("Invalid activity page size")
        if cursor is not None and (not isinstance(cursor, str) or len(cursor) > 100):
            raise ValueError("Invalid activity cursor")
        cli = self.cli()
        catalogue = cli.native("myrmeon-control", "credentials", "status", timeout=10)
        account = next((row for row in catalogue.get("accounts", [])
                        if isinstance(row, dict) and row.get("account_id") == account_id), None)
        if account is None:
            raise ValueError("Account not found")
        response = {"schema": "myrmeon-personal-activity/1", "account": account_id,
                    "orders": [], "requests": [], "complete": False, "unverified": [],
                    "observed_at_ns": None}
        try:
            lane = cli.registered_lane(self.root, account)
        except Exception:
            response["reason"] = "ACCOUNT_BINDING_UNVERIFIED"
            return response
        if lane is None:
            response["reason"] = "NO_CURRENT_ACCOUNT_SERVICE"
            return response
        try:
            service = self._service(cli, lane, account)
        except (OSError, ValueError, TypeError):
            response["reason"] = "ACCOUNT_BINDING_UNVERIFIED"
            return response
        fields = {"account_id": account_id, "limit": limit}
        if cursor is not None:
            fields["cursor"] = cursor
        try:
            result = cli.personal_control(lane, "ACCOUNT_ACTIVITY", "activity-" + uuid4().hex, **fields)
        except subprocess.TimeoutExpired:
            response["reason"] = "CONTROL_QUERY_TIMEOUT"
            return response
        except (OSError, ValueError, subprocess.SubprocessError):
            response["reason"] = "ACTIVITY_QUERY_UNAVAILABLE"
            return response
        # A changed revision invalidates the entire list. Never substitute a new
        # first page for the caller's next page.
        if (not isinstance(result, dict) or result.get("status") != "OK"
                or not isinstance(result.get("requests"), list) or not isinstance(result.get("orders"), list)
                or not isinstance(result.get("unverified"), list)
                or type(result.get("complete")) is not bool
                or type(result.get("revision")) not in (int, str)
                or not isinstance(result.get("scope"), dict)
                or result["scope"].get("account") != account_id):
            response["reason"] = "ACTIVITY_REPLY_INVALID"
            return response
        normalized_orders = []
        for order in result["orders"]:
            if not isinstance(order, dict):
                continue
            row = dict(order)
            row.setdefault("qty", row.get("quantity"))
            row.setdefault("filled_qty", row.get("filled"))
            row.setdefault("native_order", {
                "time_in_force": row.get("time_in_force"),
                "order_type": row.get("order_type"),
            })
            if row.get("created_logical_ns") is None and row.get("created_ns") is not None:
                row["created_logical_ns"] = row["created_ns"]
            normalized_orders.append(row)
        return {
            "schema": "myrmeon-personal-activity/1",
            "account": account_id,
            "requests": result["requests"],
            "orders": normalized_orders,
            "complete": result["complete"],
            "unverified": result["unverified"],
            "observed_at_ns": result.get("observed_at_ns"),
            "revision": str(result["revision"]),
            "scope": dict(result["scope"], lane_id=lane.name),
            "next_cursor": result.get("next_cursor"),
            "reason": result.get("reason"),
        }


class PersonalOperator(Operator):
    """Use the saved desktop config, never the research control lane or renderer paths."""

    def __init__(self, config, program):
        if not config or not Path(config).is_absolute():
            raise ValueError("Open Myrmeon from the installed desktop to load your saved settings")
        self.config = Path(config).resolve(strict=True)
        super().__init__(self.config / "personal", program)

    def check(self):
        if account_workspace(self.config, self.program) != self.root:
            raise ValueError("Unexpected personal workspace path")
        self.root.mkdir(exist_ok=True)
        for name in ("live", "manual-contracts", "strategies", "callbacks"):
            path = self.root / name
            if path.resolve() != path:
                raise ValueError("Unexpected personal workspace path")

    def args(self, *args, **kwargs):
        result = super().args(*args, **kwargs)
        result.pg_config = self.config / "pg.json"
        result.personal_desktop = True
        result.release_ticket_guard = getattr(self, "release_ticket_guard", None)
        result.callback_profile = self.callback_profile
        return result

    def callback_profile(self, action, *, lane=None):
        # Only invoked on personal confirmation. Copy the pinned, user-selected
        # file and packaged helpers, never a path or executable supplied by MCP.
        python = Path(sys.base_prefix) / "python.exe"
        digest = action["source_sha256"]
        ext = ".exe" if action["language"] == "RUST_PROCESS" else ".py"
        files = {"operator-profile.json": json.dumps(
            {"schema":"myrmeon-personal-callback/1","python":str(python)}).encode()}
        if ext == ".py":
            if not python.is_file():
                raise ValueError("Missing direct desktop Python interpreter")
            for name in ("myrmeon_callback_host.py", "myrmeon_strategy.py"):
                files["program/tools/research/" + name] = (self.program / "tools/research" / name).read_bytes()
        key = sha256(b"".join(sha256(data).digest() for data in files.values())).hexdigest()
        folder = (self.root / "callbacks" / key if lane is None else lane / "callbacks" / digest)
        source = "strategies/" + digest + ext
        files[source] = (self.root / source).read_bytes()
        if sha256(files[source]).hexdigest() != digest:
            raise ValueError("Strategy digest changed")
        for name, data in files.items():
            target = folder / name
            if target.resolve() != target:
                raise ValueError("Unexpected callback profile path")
            target.parent.mkdir(parents=True, exist_ok=True)
            try:
                with target.open("xb") as stream:
                    stream.write(data)
            except FileExistsError:
                if target.stat().st_size != len(data) or target.read_bytes() != data:
                    raise ValueError("Existing callback profile differs")
        return folder


def public_ticket_market(params):
    from decimal import Decimal
    from myrmeon_mcp_polymarket import GAMMA, CLOB, market_claim_fields, market_fee_bps, read_public
    mid, token = params.get("market_id"), params.get("asset_id")
    if (set(params) != {"operation","market_id","asset_id"} or not isinstance(mid,str)
            or not re.fullmatch("[0-9]{1,24}",mid) or not isinstance(token,str)
            or not re.fullmatch("[0-9]{0,80}",token)):
        raise ValueError("Expected a numeric market ID and optional token ID")
    row,_=read_public(GAMMA,"/markets/"+mid,{})
    if (row.get("id")!=mid or row.get("closed") is not False
            or row.get("acceptingOrders") is not True or row.get("active") is False):
        raise ValueError("Market identity or trading status unavailable")
    result=dict(market=market_claim_fields(row))
    if not token:
        return result
    ids=row.get("positionIds") or row.get("clobTokenIds")
    if isinstance(ids,str):
        ids=json.loads(ids)
    if not isinstance(ids,list) or ids.count(token)!=1:
        raise ValueError("Outcome does not belong to this market")
    book,_=read_public(CLOB,"/book",{"token_id":token})
    if (book.get("asset_id")!=token or not row.get("conditionId")
            or book.get("market")!=row["conditionId"]
            or ("version" in book and book["version"]!=row.get("version"))):
        raise ValueError("Order book identity mismatch")
    tick=Decimal(str(book.get("tick_size")))
    if not tick.is_finite() or not 0<tick<1:
        raise ValueError("Invalid price tick")
    result.update(tick_size=format(tick,"f"),asset_id=token)
    fee = market_fee_bps(row)
    if fee is not None:
        result["fee_bps"] = str(fee)
    for key,fn in (("asks",min),("bids",max)):
        prices=[Decimal(str(level["price"])) for level in book.get(key,[]) if Decimal(str(level["size"]))>0]
        if prices and all(p.is_finite() and 0<p<1 for p in prices):
            result[key]=format(fn(prices),"f")
    return result


def handle(program, action, params, bridge=None):
    if action=="manage" and params.get("operation")=="PUBLIC_TICKET_MARKET":
        return public_ticket_market(params)
    root = os.environ.get("MYRMEON_OPERATOR_ROOT")
    if root is not None:
        if not root:
            raise ValueError("Invalid operator profile")
        operator = Operator(root, program)
    else:
        operator = PersonalOperator(os.environ.get("MYRMEON_DESKTOP_CONFIG_ROOT"), program)
    operator.bridge = bridge
    if action == "account_refresh" and set(params) == {"account"}:
        operator.check()
        return operator.refresh_account(params["account"])
    if action == "account_stop" and set(params) == {"account", "target", "command_id"}:
        # Never queue an emergency behind a review or a recovery operation.
        return operator.account_stop(**params)
    with ExitStack() as guard:
        if not LOCK.acquire(blocking=False):
            raise ValueError("An operator action is in progress")
        guard.callback(LOCK.release)
        if isinstance(operator, PersonalOperator) and action in ("review", "confirm"):
            # Only a pinned, already registered ticket may switch from the
            # general bridge guard to its own cross-process request lock.
            operator.release_ticket_guard = guard.close
        if action == "accounts" and not params:
            operator.check()
            return operator.accounts()
        if action == "activity" and "account" in params and set(params) <= {"account", "cursor", "limit"}:
            operator.check()
            limit = params.get("limit")
            return operator.activity(params["account"], params.get("cursor"),
                                     25 if limit is None else limit)
        if action == "import" and set(params) == {"source", "language", "digest"}:
            return operator.stage_strategy(**params)
        if action == "review" and set(params) in ({"intent", "account"}, {"intent", "account", "language"}):
            return operator.review(params["intent"], params["account"], params.get("language","en"))
        if action == "confirm" and set(params) == {"id", "review_sha256"}:
            return operator.confirm(params["id"], params["review_sha256"])
        if action == "submitted" and not params:
            return operator.submitted()
        if action == "manage":
            return operator.manage(params)
        raise ValueError("Unknown operator action")
