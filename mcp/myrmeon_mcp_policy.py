#!/usr/bin/env python3
"""Trusted local grant / approval policy for the Myrmeon management MCP facade.

Design invariants (auditable, enforced by construction):

* Grants and approvals are files owned by an **external operator / Parent** principal.
  This server only ever *reads* them. There is no code path here that writes a grant
  or an approval, therefore self-grant and self-approval are impossible, not merely
  refused.
* The principal is fixed by the operator environment (``MYRMEON_MCP_PRINCIPAL``); tool
  arguments can never carry a principal, scope or approval. A caller cannot widen its
  own authority.
* Each tool declares the exact scope set it requires. A scoped call requires an
  unexpired grant of the fixed principal containing **all** required scopes. The
  loopback workbench has local read access to its research catalog and Backtests.
* Write tools additionally need an existing approval matching
  ``(action, digest, scope)`` and unexpired. The digest is the deterministic
  validation digest produced by the real Rust validator for the exact request payload,
  so an approval for one manifest can never authorize a different one.

The ``execute_once`` scope also requires the exact operator-approved prepared-lane
binding. It does not imply the ability to authorize a new contract.
"""

from __future__ import annotations

import hashlib
import json
import os
import time
from pathlib import Path
from typing import Any

SCOPES = ("research", "data", "deploy", "capital", "control", "execute_once", "capital_use", "capital_manage", "risk_select", "paper", "live_proposal", "live_read")
CAPITAL_SCOPES = frozenset({"capital_use", "capital_manage", "risk_select"})

#: The only AI capabilities exposed to users.  The older names remain readable
#: for migration/audit only and never grant a new capability by themselves.
CAPABILITIES = ("research", "paper", "live_proposal", "live_read")
DEFAULT_CAPABILITIES = {"research": True, "paper": True, "live_proposal": False, "live_read": False}
CAPABILITY_GRANT_ID = "ai-access"
CAPABILITY_SOURCE = "desktop-ai-access"
LEGACY_SCOPES = frozenset(set(SCOPES) - set(CAPABILITIES))

GRANT_SCHEMA = "myrmeon-mcp-grants/1"
APPROVAL_SCHEMA = "myrmeon-mcp-approvals/1"

# Task detail and activity also check task type before applying local read access.
WORKBENCH_RESEARCH_READS = frozenset({"list_research_experiments", "read_research_experiment",
                                      "read_interval_series", "read_prediction_study", "read_event_study", "list_prediction_segments", "list_datasets", "get_dataset_quality", "read_market_history",
                                      "list_backtest_versions", "list_backtest_runs", "read_backtest_result",
                                      "read_backtest_diagnostics"})
WORKBENCH_READS = WORKBENCH_RESEARCH_READS | {"get_task", "get_local_activity", "get_storage_usage"}
# These are exposed UI actions, not a grant: the facade still calls _authorize.
WORKBENCH_RESEARCH_ACTIONS = frozenset({"freeze_prediction_study", "run_prediction_study", "record_prediction_books", "select_prediction_segment",
                                      "register_research_experiment", "submit_backtest", "cancel_backtest", "prepare_backtest_data", "compose_strategy",
                                      "prepare_backtest_example", "register_backtest_dataset",
                                      "register_backtest_target", "get_strategy_language"})
WORKBENCH_TOOLS = WORKBENCH_READS | WORKBENCH_RESEARCH_ACTIONS


class PolicyError(Exception):
    """A named authorization failure. Never carries secret values."""

    def __init__(self, code: str, detail: str = ""):
        super().__init__(f"{code}: {detail}" if detail else code)
        self.code = code
        self.detail = detail


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8", "replace")).hexdigest()


def load_json_store(path: Path, schema: str, what: str) -> dict[str, Any]:
    """Load a small operator-owned JSON store with a strict schema tag."""
    try:
        raw = path.read_text(encoding="utf-8-sig")
    except FileNotFoundError as exc:
        raise PolicyError(f"{what.upper()}_STORE_MISSING", f"{path}") from exc
    except (OSError, UnicodeDecodeError) as exc:
        raise PolicyError(f"{what.upper()}_STORE_UNREADABLE", f"{path}: {exc}") from exc
    return _parse_store(raw, path, schema, what)


def _parse_store(raw: bytes | str, path: Path, schema: str, what: str) -> dict[str, Any]:
    try:
        document = json.loads(raw.decode("utf-8-sig") if isinstance(raw, bytes) else raw)
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise PolicyError(f"{what.upper()}_STORE_INVALID", f"{path}: {exc}") from exc
    if not isinstance(document, dict):
        raise PolicyError(f"{what.upper()}_STORE_INVALID", f"{path}: not a JSON object")
    if document.get("schema") != schema:
        raise PolicyError(
            f"{what.upper()}_STORE_INVALID",
            f"{path}: schema must be {schema}",
        )
    return document


class GrantStore:
    """Read-only view of the operator-issued grants for one fixed principal."""

    def __init__(self, path: Path, principal: str, now_ns: int | None = None):
        self.path = path
        self.principal = principal
        self._now_ns = now_ns
        self._document: dict[str, Any] | None = None
        self._error: PolicyError | None = None

    def _load(self, raw: bytes | None = None) -> dict[str, Any]:
        try:
            document = (load_json_store(self.path, GRANT_SCHEMA, "grants") if raw is None
                        else _parse_store(raw, self.path, GRANT_SCHEMA, "grants"))
            store_principal = document.get("principal")
            if not isinstance(store_principal, str) or not store_principal:
                raise PolicyError("GRANTS_STORE_INVALID", "missing principal")
            if store_principal != self.principal:
                raise PolicyError(
                    "GRANT_PRINCIPAL_MISMATCH",
                    f"server principal {self.principal!r} has no grants in {self.path}",
                )
            grants = document.get("grants")
            if not isinstance(grants, list):
                raise PolicyError("GRANTS_STORE_INVALID", "grants must be an array")
            for grant in grants:
                if not isinstance(grant, dict):
                    raise PolicyError("GRANTS_STORE_INVALID", "grant is not an object")
                grant_id = grant.get("grant_id")
                if not isinstance(grant_id, str) or not grant_id:
                    raise PolicyError("GRANTS_STORE_INVALID", "grant_id is required")
                scopes = grant.get("scopes")
                if not isinstance(scopes, list) or any(
                    not isinstance(scope, str) or scope not in SCOPES for scope in scopes
                ):
                    raise PolicyError(
                        "GRANTS_STORE_INVALID",
                        f"grant {grant_id} declares an unknown scope",
                    )
                if type(grant.get("revoked", False)) is not bool:
                    raise PolicyError("GRANTS_STORE_INVALID", "revoked must be boolean")
                if type(grant.get("expires_at_ns")) is not int:
                    raise PolicyError(
                        "GRANTS_STORE_INVALID",
                        f"grant {grant_id} must declare expires_at_ns",
                    )
                if CAPITAL_SCOPES.intersection(scopes):
                    binding = grant.get("capital_grant")
                    if (not isinstance(binding, dict) or set(binding) != {"lane", "grant_id", "grant_generation", "task_id"}
                            or any(not isinstance(binding[key], str) or not binding[key] for key in ("lane", "grant_id", "task_id"))
                            or type(binding["grant_generation"]) is not int or binding["grant_generation"] <= 0):
                        raise PolicyError("GRANTS_STORE_INVALID", f"grant {grant_id} must bind an exact capital lane, grant and task")
            self._document = document
            return document
        except PolicyError as error:
            self._error = error
            raise

    def _snapshot(self) -> tuple[list[dict[str, Any]], list[dict[str, Any]], int]:
        grants = self._load()["grants"]
        now = self._now_ns if self._now_ns is not None else time.time_ns()
        return grants, self._active(grants, now), now

    @staticmethod
    def _active(grants, now):
        return [g for g in grants if not g.get("revoked") and g["expires_at_ns"] > now]

    def granted_scopes(self) -> list[str]:
        """Union of scopes from unexpired grants of the fixed principal."""
        _, active, _ = self._snapshot()
        return [scope for scope in SCOPES if any(scope in grant["scopes"] for grant in active)]

    def capital_grants(self) -> list[dict[str, Any]]:
        _, active, _ = self._snapshot()
        return [{**grant["capital_grant"], "scopes": sorted(CAPITAL_SCOPES.intersection(grant["scopes"])),
                 "expires_at_ns": grant["expires_at_ns"]}
                for grant in active if CAPITAL_SCOPES.intersection(grant["scopes"])]

    def authorize(self, required_scopes: tuple[str, ...], *, execution: dict[str, str] | None = None,
                  capital_grant: dict[str, Any] | None = None) -> dict[str, Any]:
        """Return the authorizing grant, or raise a named PERMISSION_DENIED."""
        _, active, _ = self._snapshot()
        granted = sorted({scope for grant in active for scope in grant["scopes"]})
        for grant in active:
            if "execute_once" in required_scopes and (execution is None or grant.get("single_contract") != execution):
                continue
            if CAPITAL_SCOPES.intersection(required_scopes) and (capital_grant is None or grant.get("capital_grant") != capital_grant):
                continue
            if all(scope in grant["scopes"] for scope in required_scopes):
                return {
                    "grant_id": grant["grant_id"],
                    "scopes": grant["scopes"],
                    "expires_at_ns": grant["expires_at_ns"],
                    "granted_scopes": granted,
                }
        if "execute_once" in required_scopes:
            detail = "No unexpired execute_once grant covers this prepared lane and contract"
        elif CAPITAL_SCOPES.intersection(required_scopes):
            detail = f"No unexpired {', '.join(required_scopes)} scope covers this capital lane, grant, generation and task"
        else:
            detail = f"principal {self.principal!r} lacks required scopes {list(required_scopes)!r}; granted {granted!r}"
        raise PolicyError("PERMISSION_DENIED", detail)

    @staticmethod
    def _capabilities(grants, active):
        """Resolve policy and its witnesses together. Even an expired managed row blocks fallback."""
        def managed(row):
            return row["grant_id"] == CAPABILITY_GRANT_ID or row.get("source") == CAPABILITY_SOURCE

        configured = any(map(managed, grants))
        migration = bool(grants) if not configured else any(
            not managed(g) and set(g["scopes"]) & (LEGACY_SCOPES | {"research"}) for g in active)
        matches = {key: [] for key in CAPABILITIES}
        if not grants:
            for key, enabled in DEFAULT_CAPABILITIES.items():
                if enabled:
                    matches[key].append(dict(grant_id="ai-default", expires_at_ns=MAX_GRANT_EXPIRES_AT_NS,
                                             source="DEFAULT"))
        else:
            scopes = {scope for g in active for scope in g["scopes"]}
            for grant in active:
                if configured:
                    if not managed(grant):
                        continue
                    keys = set(grant["scopes"]).intersection(CAPABILITIES)
                elif set(grant["scopes"]) & {"research", "data"}:
                    # Preserve the documented legacy research/data migration.
                    keys = {"research", "paper"} if scopes <= {"research", "data"} else {"research"}
                else:
                    continue
                for key in keys:
                    matches[key].append(dict(grant_id=grant["grant_id"], expires_at_ns=grant["expires_at_ns"],
                                             source="MANAGED" if configured else "MIGRATION"))
        for rows in matches.values():
            rows.sort(key=lambda row: (-row["expires_at_ns"], row["grant_id"]))
        state = {key: bool(rows) for key, rows in matches.items()}
        state.update(configured=configured, migration_required=migration)
        return state, matches

    def capability_state(self, raw: bytes | None = None) -> dict[str, Any]:
        """Use the exact bytes of the optimistic revision when supplied."""
        if raw is None:
            grants, active, _ = self._snapshot()
        else:
            grants = self._load(raw)["grants"]
            now = self._now_ns if self._now_ns is not None else time.time_ns()
            active = self._active(grants, now)
        return self._capabilities(grants, active)[0]

    def require_capabilities(self, required: tuple[str, ...] | list[str] = ()) -> dict[str, Any]:
        """Read once per call, including base tools that display the current rights."""
        for capability in required:
            if capability not in CAPABILITIES:
                raise PolicyError("INVALID_CAPABILITY", f"unknown AI capability {capability!r}")
        grants, active, now = self._snapshot()
        state, matches = self._capabilities(grants, active)
        missing = [key for key in required if not state[key]]
        if missing:
            raise PolicyError("PERMISSION_DENIED", "AI capability is off: " + ", ".join(missing))
        granted = [key for key in CAPABILITIES if state[key]]
        # Any matching grant suffices per capability. All requested capabilities
        # must remain available together. Never name one grant for a split decision.
        evidence = {key: matches[key] for key in required or granted}
        chosen = [rows[0] for rows in evidence.values()]
        single = chosen and all(row == chosen[0] for row in chosen)
        return dict(grant_id=chosen[0]["grant_id"] if single else None,
                    scopes=granted, granted_scopes=granted, capability_grants=evidence,
                    checked_at_ns=now, expires_at_ns=min((g["expires_at_ns"] for g in chosen), default=None))


class ApprovalStore:
    """Read-only view of external Parent/operator approvals."""

    def __init__(self, path: Path | None, now_ns: int | None = None):
        self.path = path
        self._now_ns = now_ns
        self._document: dict[str, Any] | None = None
        self._error: PolicyError | None = None

    def _load(self) -> dict[str, Any]:
        if self.path is None:
            self._error = PolicyError(
                "APPROVAL_STORE_NOT_CONFIGURED",
                "no trusted approval store is configured for this server",
            )
            raise self._error
        try:
            document = load_json_store(self.path, APPROVAL_SCHEMA, "approval")
            approvals = document.get("approvals")
            if not isinstance(approvals, list):
                raise PolicyError(
                    "APPROVAL_STORE_INVALID", "approvals must be an array"
                )
            self._document = document
            return document
        except PolicyError as error:
            self._error = error
            raise

    def verify(
        self, approval_ref: str, action: str, digest: str, required_scope: str
    ) -> dict[str, Any]:
        """Verify an approval binds exactly (action, digest, scope) and is unexpired."""
        document = self._load()
        now = self._now_ns if self._now_ns is not None else time.time_ns()
        for entry in document["approvals"]:
            if not isinstance(entry, dict):
                raise PolicyError("APPROVAL_STORE_INVALID", "approval is not an object")
            if entry.get("approval_ref") != approval_ref:
                continue
            if entry.get("used") is True:
                raise PolicyError("APPROVAL_ALREADY_USED", "external approval verification failed")
            expires = entry.get("expires_at_ns")
            if not isinstance(expires, int):
                raise PolicyError(
                    "APPROVAL_STORE_INVALID", "approval must declare expires_at_ns"
                )
            if expires <= now:
                raise PolicyError("APPROVAL_EXPIRED", "external approval verification failed")
            if entry.get("action") != action:
                raise PolicyError("APPROVAL_ACTION_MISMATCH", "external approval verification failed")
            if entry.get("digest") != digest:
                raise PolicyError("APPROVAL_DIGEST_MISMATCH", "external approval verification failed")
            if entry.get("scope") != required_scope:
                raise PolicyError("APPROVAL_SCOPE_MISMATCH", "external approval verification failed")
            if entry.get("approved_by") in (None, "", "self", "mcp"):
                raise PolicyError(
                    "APPROVAL_NOT_EXTERNAL",
                    "approval must carry an external Parent/operator approved_by",
                )
            return {
                "approval_ref_sha256_prefix": sha256_text(approval_ref)[:16],
                "action": action,
                "scope": required_scope,
                "digest": digest,
                "approved_by": entry.get("approved_by"),
                "expires_at_ns": expires,
            }
        raise PolicyError("APPROVAL_UNKNOWN", "external approval verification failed")


MARKET_RECORDING_TOOLS = ("start_market_recording", "stop_market_recording", "check_market_feed")
PAPER_LIFECYCLE_TOOLS = ("start_paper_service", "shutdown_paper_service", "pause_paper_strategy", "resume_paper_strategy")
LIVE_READ_TOOLS = frozenset({"get_live_account", "get_live_activity", "get_live_contract", "get_live_pending_review"})

#: The exact scopes each v2 tool requires. This table is the machine-readable
#: permission matrix exported to evidence and asserted by the SDK probe.
TOOL_SCOPES: dict[str, tuple[str, ...]] = {
    **{name: ("research",) for name in MARKET_RECORDING_TOOLS},
    **{name: ("paper",) for name in PAPER_LIFECYCLE_TOOLS},
    **{name: ("live_read",) for name in LIVE_READ_TOOLS},
    # research
    "list_components": ("research",),
    "market_overview": ("research",),
    "local_market_capabilities": ("research",),
    "search_local_data": ("research",),
    "get_market_data_schema": ("research",),
    "inspect_data_sample": ("research",),
    "validate_data_mapping": ("research",),
    "validate_market_data": ("research",),
    "register_dataset": ("research",),
    "get_dataset_capabilities": ("research",),
    "read_dataset_rows": ("research",),
    "read_local_fields": ("research",),
    "validate_strategy_manifest": ("research", "data"),
    # data
    "list_market_sources": ("data",),
    # deploy (write: requires an external approval bound to the validation digest)
    "submit_strategy_plan": ("deploy",),
    # research/backtest (write: durable task creation, no order path)
    "submit_backtest": ("research", "data"),
    "cancel_backtest": ("research", "data"),
    # read task state
    "get_task": ("control",),
    # control
    "status": ("control",),
    "system_status": ("control",),
    "request_stop": ("control",),
    "request_recovery": ("control",),
}

#: Tools that mutate something and therefore require a caller idempotency key.
WRITE_TOOLS = ("submit_strategy_plan", "submit_backtest", "cancel_backtest", "request_stop", "request_recovery",
               "start_market_recording", "stop_market_recording", *PAPER_LIFECYCLE_TOOLS)

#: Tools whose side effect is a durable management task (safe to resolve from the task
#: record after a crash); control commands are not safely retryable.
TASK_EFFECT_TOOLS = ("submit_strategy_plan", "submit_backtest")
CONTROL_EFFECT_TOOLS = ("request_stop", "request_recovery")

#: Tools that require a trusted external approval and the scope that approval must name.
APPROVAL_REQUIRED: dict[str, str] = {
    "submit_strategy_plan": "deploy",
}

#: Scope that owns each task type (used by get_task authorization).
TASK_OWNER_SCOPE = {
    "STRATEGY_PLAN": "deploy",
    "BACKTEST": "research",
}

# ---------------------------------------------------------------------------
# User-facing AI capabilities (the only permission model MCP exposes).
# ---------------------------------------------------------------------------

#: Tools that need no capability beyond a readable grant document.
BASE_TOOLS = frozenset({"get_session_context", "get_local_activity", "open_workbench"})

# Members inherit the research audience and closed-world read annotations.
LOCAL_RESEARCH_READS = frozenset({
    "market_overview", "local_market_capabilities", "search_local_data", "read_local_fields",
    "read_backtest_diagnostics", "get_strategy_language", "get_component_plan", "read_research_report",
})

# A successful return completes the named operation. No queue, service control,
# replacement of existing registrations or Live effects belong in this group.
SYNC_RESEARCH_TOOLS = frozenset({
    "run_interval_backtest", "run_interval_portfolio", "run_prediction_study",
    "register_research_experiment", "prepare_backtest_data", "prepare_backtest_example",
    "register_backtest_dataset", "register_backtest_target", "register_dataset",
    "select_prediction_segment", "freeze_prediction_study",
})

RESEARCH_TOOLS = frozenset({
    *LOCAL_RESEARCH_READS, *SYNC_RESEARCH_TOOLS,
    "update_research_objective", "list_components", "list_market_sources", "get_market_data_schema",
    "inspect_data_sample",
    "validate_data_mapping",
    "validate_market_data",
    "get_dataset_capabilities",
    "read_dataset_rows",
    "validate_strategy_manifest", "submit_backtest", "cancel_backtest",
    "get_storage_usage", "set_storage_retention", "read_research_method",
    "run_interval_series", "read_interval_series", "read_interval_result",
    "discover_polymarket_markets", "read_polymarket_book", "read_polymarket_trades",
    "list_datasets", "get_dataset_quality", "read_market_history", "get_market_snapshot",
    "list_market_captures", "read_market_capture", "read_recent_market", *MARKET_RECORDING_TOOLS,
    "compose_strategy", "generate_contract",
    "list_backtest_versions", "list_backtest_runs",
    "read_backtest_result", "list_research_experiments",
    "read_research_experiment", "record_prediction_books", "list_prediction_segments",
    "read_event_study", "read_prediction_study", "get_task",
})

#: Paper management is PAPER-only.  get_task is handled dynamically by task type.
PAPER_TOOLS = frozenset({
    *PAPER_LIFECYCLE_TOOLS, "submit_strategy_plan", "request_paper_activation", "get_paper_strategy",
    "get_strategy_versions", "get_task", "status", "system_status", "request_stop",
})

LIVE_PROPOSAL_TOOLS = frozenset({"propose_contract"})

CAPABILITY_TOOLS = {
    "research": RESEARCH_TOOLS,
    "paper": PAPER_TOOLS,
    "live_proposal": LIVE_PROPOSAL_TOOLS,
    "live_read": LIVE_READ_TOOLS,
}

#: Tool -> acceptable capabilities (any one).  ``get_task`` is narrowed per task type
#: by the server so a research grant cannot read a Paper task and vice versa.
TOOL_CAPABILITIES: dict[str, tuple[str, ...]] = {}
for _capability, _tools in CAPABILITY_TOOLS.items():
    for _tool in _tools:
        TOOL_CAPABILITIES[_tool] = (*TOOL_CAPABILITIES.get(_tool, ()), _capability)

#: Ordinary AI MCP never lists these old operator/scoped capabilities.
RETIRED_TOOLS = frozenset({
    "submit_single_contract", "risk_select", "risk_status", "capital_status",
    "capital_allocate", "capital_split", "capital_top_up",
    "capital_preflight_contract", "capital_activate_contract",
    "request_recovery",
})

PUBLIC_TOOLS = BASE_TOOLS | frozenset(TOOL_CAPABILITIES)


def tool_audience(name: str) -> str:
    """Declare the widest intended Agent role. Never use this to authorize a request."""
    if name == "set_storage_retention":
        return "human"
    if name in LIVE_PROPOSAL_TOOLS or name in LIVE_READ_TOOLS or name in {
        "open_workbench", "update_research_objective", "start_paper_service",
        "shutdown_paper_service", "request_stop",
    }:
        return "parent"
    if name in RESEARCH_TOOLS or name in PAPER_TOOLS or name in BASE_TOOLS:
        return "research"
    return "human"


MAX_GRANT_EXPIRES_AT_NS = 9223372036854775807


def read_capability_state(path: Path, principal: str) -> dict[str, Any]:
    """Read the bridge-visible AI permission state and its optimistic revision."""
    path = Path(path)
    try:
        raw = path.read_bytes()
    except FileNotFoundError as exc:
        raise PolicyError("GRANTS_STORE_MISSING", str(path)) from exc
    except OSError as exc:
        raise PolicyError("GRANTS_STORE_UNREADABLE", f"{path}: {exc}") from exc
    state = GrantStore(path, principal).capability_state(raw)
    result = {capability: bool(state[capability]) for capability in CAPABILITIES}
    result.update(configured=bool(state.get("configured")), migration_required=bool(state.get("migration_required")),
                  revision=hashlib.sha256(raw).hexdigest())
    return result


def set_capability_state(path: Path, principal: str, values: dict[str, bool], *,
                         expected_revision: str | None = None, now_ns: int | None = None,
                         audit_path: Path | None = None) -> dict[str, Any]:
    """Atomically replace the user-selected capabilities in grants.json.

    This is the single writer used by the desktop bridge.  Legacy grants are backed up
    before being removed from the active list; unrelated grants and unknown fields are
    preserved.  Paper automatically enables research, never the inverse.
    """
    from myrmeon_mcp_ledger import atomic_write_text, file_lock

    # Legacy desktop clients replace the entire selection. An omitted
    # private read permission must never grant or silently retain access.
    if isinstance(values, dict) and set(values) == {"research", "paper", "live_proposal"}:
        values = {**values, "live_read": False}
    if not isinstance(values, dict) or set(values) != set(CAPABILITIES) or any(
            type(values.get(capability)) is not bool for capability in CAPABILITIES):
        raise PolicyError("INVALID_CAPABILITIES", "Provide boolean research, paper, live_proposal and live_read values")
    normalized = {capability: values[capability] for capability in CAPABILITIES}
    if normalized["paper"] and not normalized["research"]:
        normalized["research"] = True
    path = Path(path)
    now = time.time_ns() if now_ns is None else now_ns
    audit_path = Path(audit_path) if audit_path is not None else path.parent / "ai-permissions-audit.jsonl"
    lock_path = path.with_name(path.name + ".lock")
    with file_lock(lock_path):
        try:
            raw = path.read_bytes()
        except FileNotFoundError as exc:
            raise PolicyError("GRANTS_STORE_MISSING", str(path)) from exc
        except OSError as exc:
            raise PolicyError("GRANTS_STORE_UNREADABLE", f"{path}: {exc}") from exc
        revision = hashlib.sha256(raw).hexdigest()
        if expected_revision is not None and expected_revision != revision:
            raise PolicyError("GRANT_CONFLICT", "AI permissions changed elsewhere; refresh and try again")
        store = GrantStore(path, principal, now_ns=now)
        # _load validates the schema, principal, scopes and expiry fields.
        try:
            previous = store.capability_state(raw)
        except (ValueError, TypeError, KeyError) as exc:
            raise PolicyError("GRANTS_STORE_INVALID", str(exc)) from exc
        old_values = {capability: bool(previous[capability]) for capability in CAPABILITIES}
        document = store._document
        grants = document["grants"]
        managed = [grant for grant in grants
                   if grant.get("grant_id") == CAPABILITY_GRANT_ID or grant.get("source") == CAPABILITY_SOURCE]
        active = store._active(managed, now)
        # Consolidation cannot extend any remaining managed permission.
        expires_at = min((g["expires_at_ns"] for g in active), default=MAX_GRANT_EXPIRES_AT_NS)
        entry = dict(active[0]) if active else {}
        entry.update({
            "grant_id": entry.get("grant_id") if isinstance(entry.get("grant_id"), str) else CAPABILITY_GRANT_ID,
            "scopes": [capability for capability in CAPABILITIES if normalized[capability]],
            "expires_at_ns": expires_at,
            "source": CAPABILITY_SOURCE,
            "updated_at_ns": now,
        })
        # Unknown fields on unrelated grants are retained verbatim.  Every grant that
        # carried a recognized old/capability scope was part of the legacy selection
        # and is archived in the backup rather than left as an alternate authority.
        # Always drop every previous managed entry, including empty all-off ones.
        # Treating an empty managed grant as "unrelated" would accumulate duplicate
        # ai-access rows each time the user turns everything off and on again.
        unrelated = [grant for grant in grants
                     if not (grant.get("grant_id") == CAPABILITY_GRANT_ID
                             or grant.get("source") == CAPABILITY_SOURCE)
                     and not (set(grant.get("scopes", [])) & set(SCOPES))]
        document["grants"] = [entry, *unrelated]
        stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(now / 1_000_000_000))
        backup = path.with_name(f"{path.name}.bak-{stamp}")
        suffix = 1
        while backup.exists():
            backup = path.with_name(f"{path.name}.bak-{stamp}-{suffix}")
            suffix += 1
        backup.write_bytes(raw)
        atomic_write_text(path, json.dumps(document, ensure_ascii=False, indent=2) + "\n")
        written = path.read_bytes()
        updated = GrantStore(path, principal, now_ns=now).capability_state(written)
        result = {capability: bool(updated[capability]) for capability in CAPABILITIES}
        result.update(configured=bool(updated.get("configured")),
                      migration_required=bool(updated.get("migration_required")),
                      revision=hashlib.sha256(written).hexdigest(), changed=True,
                      backup=backup.name)
        # Local, non-secret audit trail.  A failure to append the audit does not undo
        # the already durable grants write, but is reported to the caller.
        record = {
            "schema": "myrmeon-ai-permissions-audit/1",
            "at_ns": now, "principal": principal, "source": "desktop", "operator": os.environ.get("USERNAME") or "local-operator",
            "old": old_values, "new": normalized, "migration": bool(previous.get("migration_required")),
            "backup": backup.name,
        }
        try:
            audit_path.parent.mkdir(parents=True, exist_ok=True)
            with audit_path.open("a", encoding="utf-8") as handle:
                handle.write(json.dumps(record, ensure_ascii=False, sort_keys=True) + "\n")
                handle.flush()
                os.fsync(handle.fileno())
        except OSError as error:
            result["audit_error"] = f"{type(error).__name__}: {error}"
        result["audit_path"] = str(audit_path)
        return result
