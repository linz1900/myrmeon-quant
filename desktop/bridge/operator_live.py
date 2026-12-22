"""Desktop-owned contract handoff. Optional sealed profiles retain their OS checks."""
from __future__ import annotations

import argparse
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


def read_account_status(cli, lane, watch_required, summary, *, expected_scope=None):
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
                return None
            if {"journal", "service"} <= report["components"].keys():
                summary.update(service_status="offline", allowed_actions=["resume"], detail=None)
        return None
    if not isinstance(status, dict) or (expected_scope is not None and (
            status.get("mode") != "LIVE" or status.get("scope") != expected_scope
            or not status.get("writer_instance_id"))):
        summary.update(service_status="control_unavailable", allowed_actions=["retry"])
        return None
    responsibilities = status.get("responsibilities") if isinstance(status.get("responsibilities"), dict) else {}
    risk = responsibilities.get("risk")
    risk = risk if isinstance(risk, dict) else {}
    runtime = risk.get("account_runtime")
    runtime = runtime if isinstance(runtime, dict) else {}
    watch = risk.get("account_watch")
    watch = watch if isinstance(watch, dict) else {}
    summary["last_sync_at_ns"] = watch.get("last_match_ns")
    market = status.get("market")
    if isinstance(market, dict) and isinstance(market.get("readers"), list):
        summary["market_data_disconnected"] = not market["readers"]
    summary["service_control"] = {
        "send_control": status.get("send_control"),
        "stopped": status.get("stopped"),
        "gateway_stopped": status.get("gateway_stopped"),
        "restore_epoch": status.get("restore_epoch"),
        "restore_reason": status.get("restore_reason"),
        "journal_durable": responsibilities.get("journal_durable"),
        "writer_instance_id": status.get("writer_instance_id"),
    }
    synced = (runtime.get("sync_ready") is True and risk.get("conflict") is not True
              and (not (watch_required or watch) or watch.get("trusted") is True))
    reason = status.get("stop_reason")
    if status.get("economic_restore_complete") is not True:
        summary["service_status"] = "needs_review"
        summary["detail"] = status.get("restore_reason") or "ECONOMIC_RESTORE_INCOMPLETE"
        summary["missing_evidence"] = cli._missing_recovery_evidence(
            lane, status.get("restore_epoch"), status.get("writer_instance_id"))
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
        if initial and result["status"] == "FUNDING_PENDING":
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
            review = {}
            try:
                review = json.loads((folder / (identity + ".review.json")).read_text(encoding="utf8"))
                if review.get("market_only") is True:
                    continue
                label = review["strategy"]
                state = "SUBMISSION_UNKNOWN"
                receipt = folder / (identity + ".result.json")
                if receipt.is_file():
                    state = json.loads(receipt.read_text(encoding="utf8"))["status"]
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
            if (set(params) != {"id","operation","section","offset"} or section not in ("orders","decisions")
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
                status = self.manage(dict(id=identity,operation="STATUS"))
                rows = [] if section=="decisions" or int(offset) else [
                    dict(o,qty=o.get("quantity"),filled_qty=o.get("filled"),
                         native_order={key:o.get(key) for key in ("time_in_force","order_type")})
                    for o in status["orders"]]
                return dict(id=identity,data=rows,next_offset=None)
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
                               and o["cancelable"] for o in before["orders"]):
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
            rows = response.get("orders") or []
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
            if before["revision"]!=params["revision"] or not before["restored"]:
                raise ValueError("Refresh the original contract")
            ack = cli.native("myrmeon-control","--config",str(lane/"control.json"),"--action","stop",
                "--strategy",recorded["strategy"],"--command-id",uuid4().hex,"--reason","manual strategy stop")
            if (ack.get("strategy")!=recorded["strategy"] or ack.get("status")!="STOPPED"
                    or not ack.get("memory_gate_closed") or not ack.get("strategy_stopped")):
                raise ValueError("Strategy stop not confirmed. Check orders")
            return self.manage(dict(id=identity,operation="STATUS"))
        if action == "HISTORY":
            selector = [contract] if book else []
            result = cli.native("myrmeon-control","history-live",str(lane),section,offset,"25",*selector,timeout=90)
            if (result.get("mode") not in ("LIVE","LIVE_CONTROLLED") or result.get("section") != section
                    or result.get("lane_id") != lane.name or result.get("strategy_id") != recorded["strategy"]
                    or result.get("account") != service["domain"]["account"] or result.get("source") != "journal"
                    or not isinstance(result.get("data"),list)):
                raise ValueError("History binding mismatch")
            return {"id":identity, "data":result["data"], "next_offset":result.get("next_offset")}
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
            policy_sources = (service.get("account_policy") or {}).get("sources") or {}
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
                "max_open_orders": (cli.PERSONAL_OPEN_UNBOUNDED
                                    if (service.get("account_policy") or {}).get("schema") == "personal-policy/1"
                                    and policy_sources.get("max_open_orders") == "DEFAULT"
                                    else limits.get("max_open_orders")),
                "price_band_bps": limits.get("price_band_bps"),
                "fee_upper_bps": service.get("fee_bps"),
                "initial_margin_bps": (service.get("perp") or {}).get("initial_margin_bps"),
                "maintenance_margin_bps": (service.get("perp") or {}).get("maintenance_margin_bps"),
                "sources": {key: policy_sources.get(key) for key in (
                    "capital.cap", "max_order_notional", "max_in_flight_notional",
                    "max_open_orders", "min_order_notional", "price_band_bps",
                    "max_position_notional", "max_account_position_notional")},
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
            self._service_summary(cli, lane, watch_required, summary)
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

    def resume_account(self, account_id, *, deadline=None):
        """Explicit recovery for the verified current account, never receipt authority."""
        if deadline is None:
            deadline = time.monotonic()+112
        cli = self.cli()
        try:
            lane = self._current_lane(cli, account_id, deadline=deadline)
        except (subprocess.TimeoutExpired, TimeoutError) as error:
            raise cli.control_query_fault(error) from error
        cli.resume_personal_account(lane, deadline=deadline)
        return {"schema": "myrmeon-personal-resume/1", "account_id": account_id, "status": "OK"}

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
            "scope": result["scope"],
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
    if not LOCK.acquire(blocking=False):
        raise ValueError("An operator action is in progress")
    try:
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
    finally:
        LOCK.release()
