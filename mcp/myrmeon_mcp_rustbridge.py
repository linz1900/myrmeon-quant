#!/usr/bin/env python3
"""Bridge from the Python management MCP facade to the trusted Rust binaries.

Every discovery/validation fact the facade reports is produced by a real compiled Rust
binary of this candidate tree; the Python side never re-implements component or
manifest semantics:

* ``list_components`` / ``validate_strategy_manifest`` are new example binaries of
  ``myrmeon-core`` (``native/myrmeon-core/examples/``), built with the candidate tree and
  no added dependencies,
* ``myrmeon-replay`` is the real deterministic backtest runner (shared Rust kernel),
* ``myrmeon-control`` is the real control client for the trusted trading service.

The bridge records the SHA-256 of each executable and the SHA-256 of its stdout so the
evidence can prove which binary produced which fact.
"""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import time
from pathlib import Path
from typing import Any

MAX_TEXT_IN_REPORT = 400


class BridgeError(Exception):
    def __init__(self, code: str, detail: str = ""):
        super().__init__(f"{code}: {detail}" if detail else code)
        self.code = code
        self.detail = detail


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8", "replace")).hexdigest()


def _bounded(text: str, limit: int = MAX_TEXT_IN_REPORT) -> str:
    text = text or ""
    return text if len(text) <= limit else text[:limit] + "...[truncated]"


def _json_output(raw: bytes) -> Any:
    """Require one complete UTF-8 document, including any trailing bytes."""
    try:
        return json.loads(raw.decode("utf-8"))
    except (json.JSONDecodeError, UnicodeDecodeError):
        return None


def minimal_env() -> dict[str, str]:
    """Minimal subprocess environment: no MYRMEON_*/token/credential variables."""
    allow = ("PATH", "PATHEXT", "SYSTEMROOT", "WINDIR", "TEMP", "TMP", "USERPROFILE")
    return {key: os.environ[key] for key in allow if key in os.environ}


class RustBridge:
    def __init__(
        self,
        root: Path,
        components_bin: Path,
        validator_bin: Path,
        replay_bin: Path,
        control_bin: Path,
        runtime_adapter_source: Path,
        timeout_ms: int = 120_000,
    ):
        self.root = root
        self.components_bin = components_bin
        self.validator_bin = validator_bin
        self.replay_bin = replay_bin
        self.control_bin = control_bin
        self.runtime_adapter_source = runtime_adapter_source
        self.timeout_s = max(1.0, min(600.0, timeout_ms / 1000.0))
        self._sha_cache: dict[str, str] = {}

    # -- generic runner ------------------------------------------------------

    def binary_sha256(self, path: Path) -> str | None:
        key = str(path)
        if key in self._sha_cache:
            return self._sha_cache[key]
        try:
            digest = sha256_file(path)
        except OSError:
            return None
        self._sha_cache[key] = digest
        return digest

    def run_json(
        self,
        binary: Path,
        args: list[str],
        stdin_text: str | None = None,
        label: str = "rust",
        accept_exit_codes: tuple[int, ...] = (0,),
    ) -> dict[str, Any]:
        """Run a Rust JSON tool. Returns stdout bytes parsed as canonical JSON."""
        started = time.monotonic_ns()
        if not binary.is_file():
            raise BridgeError(
                "BINARY_MISSING",
                f"{label} executable is not present: {binary}",
            )
        try:
            completed = subprocess.run(
                [str(binary), *args],
                input=stdin_text.encode("utf-8") if stdin_text is not None else None,
                capture_output=True,
                timeout=self.timeout_s,
                shell=False,
                env=minimal_env(),
                cwd=str(self.root),
            )
        except subprocess.TimeoutExpired as exc:
            raise BridgeError(
                "BINARY_TIMEOUT", f"{label} exceeded {self.timeout_s:.0f}s"
            ) from exc
        except OSError as exc:
            raise BridgeError("BINARY_START_FAILED", f"{label}: {exc}") from exc
        duration_ms = int((time.monotonic_ns() - started) / 1_000_000)
        stdout = completed.stdout
        stderr = completed.stderr.decode("utf-8", "backslashreplace")
        parsed = _json_output(stdout)
        result = {
            "label": label,
            "binary": str(binary),
            "binary_sha256": self.binary_sha256(binary),
            "exit_code": completed.returncode,
            "duration_ms": duration_ms,
            "stdout_sha256": hashlib.sha256(stdout).hexdigest(),
            "stdout_bytes": len(stdout),
            "stderr": stderr,
            "json": parsed,
        }
        if completed.returncode not in accept_exit_codes:
            raise BridgeError(
                "BINARY_FAILED",
                f"{label} exited {completed.returncode}: {_bounded(stderr) or _bounded(stdout.decode('utf-8', 'backslashreplace'))}",
            )
        if parsed is None:
            raise BridgeError(
                "BINARY_BAD_OUTPUT",
                f"{label} returned invalid JSON ({len(stdout)} bytes, SHA-256 {result['stdout_sha256']})",
            )
        return result

    # -- discovery -----------------------------------------------------------

    def list_components(self) -> dict[str, Any]:
        run = self.run_json(self.components_bin, [], label="list_components")
        document = run["json"]
        if not isinstance(document, dict) or document.get("schema") != "myrmeon-mcp-discovery/1":
            raise BridgeError(
                "DISCOVERY_SCHEMA_MISMATCH",
                "list_components output is not myrmeon-mcp-discovery/1",
            )
        catalog = document.get("catalog")
        if not isinstance(catalog, dict):
            raise BridgeError("DISCOVERY_SCHEMA_MISMATCH", "discovery catalog missing")
        components = catalog.get("components")
        if not isinstance(components, list) or not components:
            raise BridgeError("DISCOVERY_EMPTY", "discovery registered no components")
        identities = {(item.get("component_id"), item.get("semantic_version")) for item in components}
        registered = {(item.get("component_id"), item.get("semantic_version"))
                      for item in document.get("component_versions", [])}
        if document.get("component_count") != len(components) or identities != registered or len(identities) != len(components):
            raise BridgeError("DISCOVERY_REGISTRY_MISMATCH", "compiled component descriptors and registry index differ")
        document = dict(document)
        document["rust_invocation"] = _invocation(run)
        return document

    def list_market_sources(self) -> dict[str, Any]:
        components = self.list_components()
        catalog = components["catalog"]
        drift = self._adapter_drift_check(catalog)
        sources = {
            "schema": "myrmeon-mcp-market-sources/1",
            "profile": components.get("profile"),
            "contract_revision": components.get("contract_revision"),
            "catalog_digest": components.get("catalog_digest"),
            "market_channels": catalog.get("market_channels", []),
            "known_raw_fields": catalog.get("known_raw_fields", []),
            "adapters": catalog.get("adapters", {}),
            "runtime_adapter_sources": catalog.get("runtime_adapter_sources", {}),
            "adapter_declaration_check": drift,
            "rust_invocation": components.get("rust_invocation"),
        }
        return sources

    def _adapter_drift_check(self, catalog: dict[str, Any]) -> dict[str, Any]:
        """Check catalog agreement with the actual Reader executable of this installation."""
        reader = self.control_bin.with_name("myrmeon-reader" + self.control_bin.suffix)
        actual = self.run_json(reader, ["--market-catalog"], label="reader_market_catalog")
        document = actual["json"]
        matches = (isinstance(document, dict) and document.get("schema") == "myrmeon-reader-catalog/1"
                   and document.get("wire") == catalog.get("adapters", {}).get("wire"))
        drift = [] if matches else ["Reader wire capabilities differ from the discovery build"]
        inputs = catalog.get("runtime_adapter_sources", {}).get("declared_against", [])
        # Some binary distributions have no source tree. When a source is present,
        # hash its actual bytes exactly as the compiled Rust provenance does.
        source = self.runtime_adapter_source
        if source.is_file():
            expected = next((v.get("sha256") for v in inputs if v["file"].endswith("/market_adapter.rs")), None)
            if sha256_file(source) != expected:
                drift.append("runtime adapter source differs from the discovery build")
        return {"verified": not drift, "drift": drift, "declared_against": inputs,
                "method": "compiled Reader catalog and source byte identity", "reader_invocation": _invocation(actual)}

    def validate_manifest(self, request: dict[str, Any]) -> dict[str, Any]:
        stdin = json.dumps(request, sort_keys=True, separators=(",", ":"))
        run = self.run_json(
            self.validator_bin,
            [],
            stdin_text=stdin,
            label="validate_strategy_manifest",
            accept_exit_codes=(0, 1),
        )
        document = run["json"]
        if not isinstance(document, dict) or document.get("schema") != "myrmeon-mcp-validation/1":
            raise BridgeError(
                "VALIDATOR_SCHEMA_MISMATCH",
                "validator output is not myrmeon-mcp-validation/1",
            )
        if document.get("ok") != (run["exit_code"] == 0):
            raise BridgeError(
                "VALIDATOR_INCONSISTENT",
                "validator ok flag disagrees with its exit code",
            )
        request_sha = sha256_text(stdin)
        return {
            "schema": "myrmeon-mcp-validation-result/1",
            "request_sha256": request_sha,
            "validation_digest": document.get("validation_digest"),
            "ok": document.get("ok"),
            "deterministic": document.get("deterministic"),
            "errors": document.get("errors", []),
            "checks": document.get("checks", []),
            "digests": document.get("digests", {}),
            "counts": document.get("counts", {}),
            "validator": document.get("validator", {}),
            "rust_invocation": _invocation(run),
        }

    # -- control -------------------------------------------------------------

    def control(
        self,
        config_path: Path,
        action: str,
        approval_ref: str | None = None,
        *,
        strategy: str | None = None,
        request_path: Path | None = None,
        expected_generation: int | None = None,
        reason: str | None = None,
        command_id: str | None = None,
        principal: str | None = None,
        capability_path: Path | None = None,
        historical_performance: bool = False,
        timeout_s: float | None = None,
    ) -> dict[str, Any]:
        """Dispatch one bounded management control command through ``myrmeon-control``.

        ``strategy``/``request_path``/``expected_generation``/``reason``/``command_id``
        are the I08 scoped-lifecycle arguments the Rust control client must accept
        (``--strategy``, ``--request``, ``--expected-generation``, ``--reason``,
        ``--command-id``). The request path is always a file the facade itself wrote
        under its own state directory; no caller-supplied path ever reaches this method.
        """
        if capability_path is not None:
            args = ["--action", "capital-scoped", "--capability", str(capability_path)]
        else:
            # A host can be accidentally pointed at the workbench's control file.
            # Never let a research, control or execute_once grant borrow its owner.
            if action == "operator-contract":
                raise BridgeError("PERSONAL_CONTRACT", "Personal controls belong to the desktop")
            if action != "status" and config_path.is_file():
                try:
                    lane = json.loads(config_path.read_text(encoding="utf-8-sig"))
                    owner = lane.get("principal")
                except (OSError, ValueError, AttributeError) as exc:
                    raise BridgeError("INVALID_CONTROL_CONFIG", "Cannot identify the lane") from exc
                if owner == "private-operator":
                    raise BridgeError("PERSONAL_CONTRACT", "Personal contracts are read-only to agents")
                if lane.get("mode") == "LIVE" and action not in ("strategy-status", "strategy-view"):
                    raise BridgeError("LIVE_PROPOSAL_REQUIRED", "Use propose_contract for desktop confirmation")
            args = ["--config", str(config_path), "--action", action]
            if historical_performance and action == "status":
                args.extend(["--performance", "historical"])
        if approval_ref is not None:
            args.extend(["--approval", approval_ref])
        if strategy is not None:
            args.extend(["--strategy", strategy])
        if request_path is not None:
            args.extend(["--request", str(request_path)])
        if expected_generation is not None:
            args.extend(["--expected-generation", str(int(expected_generation))])
        if reason is not None:
            args.extend(["--reason", reason])
        if command_id is not None:
            args.extend(["--command-id", command_id])
        if principal is not None:
            args.extend(["--principal", principal])
        started = time.monotonic_ns()
        if not self.control_bin.is_file():
            return {
                "ok": False,
                "error": "myrmeon-control binary is not present",
                "binary": str(self.control_bin),
                "exit_code": None,
                "reply": None,
                "duration_ms": 0,
            }
        try:
            completed = subprocess.run(
                [str(self.control_bin), *args],
                capture_output=True,
                timeout=min(self.timeout_s, timeout_s) if timeout_s is not None else self.timeout_s,
                shell=False,
                env={**minimal_env(), "MYRMEON_AGENT_CONTROL": "1"},
                cwd=str(self.root),
            )
        except subprocess.TimeoutExpired as error:
            return {
                "ok": False,
                "error": f"myrmeon-control timed out after {error.timeout:.0f}s",
                "exit_code": None,
                "reply": None,
                "duration_ms": int((time.monotonic_ns() - started) / 1_000_000),
            }
        except OSError as exc:
            return {
                "ok": False,
                "error": f"myrmeon-control failed to start: {exc}",
                "exit_code": None,
                "reply": None,
                "duration_ms": int((time.monotonic_ns() - started) / 1_000_000),
            }
        duration_ms = int((time.monotonic_ns() - started) / 1_000_000)
        stdout = completed.stdout
        stderr = completed.stderr.decode("utf-8", "backslashreplace")
        reply = _json_output(stdout)
        ok = completed.returncode == 0 and isinstance(reply, dict)
        return {
            "ok": ok,
            "error": (None if ok else f"myrmeon-control exited {completed.returncode}"
                      if completed.returncode else "control response must be one JSON object"),
            "action": action,
            "binary": str(self.control_bin),
            "binary_sha256": self.binary_sha256(self.control_bin),
            "exit_code": completed.returncode,
            "duration_ms": duration_ms,
            "reply": reply,
            "stderr": stderr,
            "stdout_sha256": hashlib.sha256(stdout).hexdigest(),
            "stdout_bytes": len(stdout),
        }

    # -- backtest (real myrmeon-replay child) ------------------------------------

    def validate_backtest_config(self, config_path: Path, expected_sha256: str) -> None:
        run = self.run_json(self.replay_bin, ["--check-config", str(config_path)],
                            label="myrmeon-replay config validation", accept_exit_codes=(0, 1))
        result = run["json"]
        if (run["exit_code"] == 1 and isinstance(result, dict)
                and result.get("error") == "INVALID_BACKTEST_CONFIG"):
            raise BridgeError("INVALID_BACKTEST_CONFIG", _bounded(result.get("detail")))
        if run["exit_code"] or not isinstance(result, dict) or result.get("ok") is not True:
            raise BridgeError("BINARY_BAD_OUTPUT", "Replay did not return a configuration validation result")
        if result.get("config_sha256") != expected_sha256:
            raise BridgeError("BACKTEST_CONFIG_CHANGED", "Replay configuration changed during validation")

    def spawn_backtest(
        self,
        config_path: Path,
        result_path: Path,
        log_path: Path,
    ) -> subprocess.Popen:
        """Start Replay under the operator's backtest service, which owns the handle."""
        if not self.replay_bin.is_file():
            raise BridgeError("BINARY_MISSING", f"myrmeon-replay not present: {self.replay_bin}")
        result_path.parent.mkdir(parents=True, exist_ok=True)
        log_path.parent.mkdir(parents=True, exist_ok=True)
        env = minimal_env()
        env["MYRMEON_REPLAY_DIAGNOSTICS"] = "1"
        flags = []
        # Only an explicit local research profile can supply executable code.
        # The request provides a digest. Never accept a path or inherit operator settings.
        profile = os.environ.get("MYRMEON_PAPER_CALLBACK_ROOT")
        if profile:
            try:
                cfg = json.loads(config_path.read_bytes())
                rules = cfg.get("strategy", {}).get("program", {}).get("rules", [])
                action = rules[0]["action"] if rules else {}
            except (ValueError, TypeError, KeyError, AttributeError) as exc:
                raise BridgeError("INVALID_BACKTEST_CONFIG", "Invalid callback program") from exc
            if action.get("kind") == "CUSTOM_STRATEGY" and action.get("language") in ("PYTHON","RUST_PROCESS"):
                if not Path(profile).is_absolute() or (Path(profile)/"operator-profile.json").exists():
                    raise BridgeError("INVALID_RESEARCH_PROFILE","Choose a separate absolute research profile")
                env["MYRMEON_PAPER_CALLBACK_ROOT"] = profile
                flags = ["--strategy-profile"]
        with log_path.open("wb") as log:
            return subprocess.Popen(
                [str(self.replay_bin), *flags, "--config", str(config_path), "--out", str(result_path)],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=log,
                shell=False,
                env=env,
                cwd=str(self.root),
            )


def _invocation(run: dict[str, Any]) -> dict[str, Any]:
    return {
        "binary": run.get("binary"),
        "binary_sha256": run.get("binary_sha256"),
        "exit_code": run.get("exit_code"),
        "duration_ms": run.get("duration_ms"),
        "stdout_sha256": run.get("stdout_sha256"),
    }

