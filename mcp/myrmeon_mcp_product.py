"""Local research, strategy and capital operations. Economic calculations stay in Rust."""
from __future__ import annotations

import heapq
import hashlib
import json
import os
import re
import tempfile
import time
from decimal import Decimal
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener

import myrmeon_mcp_polymarket as polymarket
import myrmeon_mcp_diagnostics as backtest_diagnostics
import myrmeon_paper_trace as paper_trace
import myrmeon_mcp_workbench as workbench
import myrmeon_mcp_experiments as experiments
import myrmeon_mcp_segments as segments
import myrmeon_mcp_studies as studies
from myrmeon_mcp_reports import page as report_page
from myrmeon_mcp_ledger import EFFECT_CONTROL, atomic_write_text, backtest_presentation, canonical_json, sha256_text
from myrmeon_mcp_rustbridge import BridgeError, sha256_file
from myrmeon_mcp_schema import validate

ID = {"type": "string", "minLength": 1, "maxLength": 128, "pattern": "[A-Za-z0-9][A-Za-z0-9._:-]*"}
DIGEST = {"type": "string", "pattern": "[a-f0-9]{64}"}
INT = {"type": "integer", "minimum": 0, "maximum": 9_223_372_036_854_775_807}
LIMIT = {"type": "integer", "minimum": 1, "maximum": 100}
OBJ = {"type": "object"}
VIEWS = ["assets", "positions", "orders", "fills", "fees", "risk", "performance", "exceptions", "decisions"]
SOURCE_IDENTITY = ("venue", "product", "instrument", "channel", "schema_version", "authorized_scope")
PARQUET_FORMAT = "NORMALIZED_MARKET_EVENT_PARQUET"
SEALED_LOCAL_FORMATS = {PARQUET_FORMAT, "BINANCE_TRADES_ZIP", "BINANCE_AGG_TRADES_ZIP"}


def schema(properties, required=()):
    return {"type": "object", "properties": properties, "required": list(required), "additionalProperties": False}


def array(items, minimum=0, maximum=64):
    return {"type": "array", "items": items, "minItems": minimum, "maxItems": maximum}


SOURCES = array(schema({"dataset_id": ID, "alias": ID, "sha256": DIGEST}, ("dataset_id", "alias")), 1)
WINDOW = schema({"start_ns": INT, "end_ns": INT, "warmup_start_ns": INT}, ("start_ns", "end_ns"))
QUALITY = schema({"allowed_issues": array(ID, 1), "note": {"type": "string", "minLength": 1, "maxLength": 240}}, ("allowed_issues", "note"))
POSITIVE_INT = {**INT, "minimum": 1}
CAPITAL_GRANT = {"grant_id": ID, "grant_generation": POSITIVE_INT}
CAPITAL_COMMAND = {**CAPITAL_GRANT, "command_id": ID}
CAPITAL_AMOUNT = {"type": "string", "pattern": "[0-9]{1,18}(?:\\.[0-9]{1,8})?"}
CAPITAL_SPLIT_ITEM = {"allocation_id": ID, "strategy_id": ID, "amount": CAPITAL_AMOUNT,
                      "allow_additional_principal": {"type": "boolean"}}
CAPITAL_CONTRACT_IDENTITY = {"allocation_id": ID, "contract_id": ID, "generation": POSITIVE_INT,
                             "expires_at_ms": POSITIVE_INT}
CAPITAL_EXECUTION_SCOPE = schema({"venue": ID, "product": {"enum": ["SPOT", "PERP", "PREDICTION_CLAIM"]},
                                  "instrument": ID}, ("venue", "product", "instrument"))
CAPITAL_PREFLIGHT = {**CAPITAL_COMMAND, **CAPITAL_CONTRACT_IDENTITY, "kind": {"const": "CONTINUOUS"},
                     "strategy_request": schema({"schema": {"type": "string", "const": "myrmeon-manifest-validation-request/1"},
                         "execution_scope": CAPITAL_EXECUTION_SCOPE, "manifest": OBJ, "program": OBJ},
                         ("schema", "execution_scope", "manifest", "program"))}


def capital_activation():
    contract = {**CAPITAL_CONTRACT_IDENTITY, "strategy_id": ID, "kind": {"const": "CONTINUOUS"},
                "execution_id": {"type": "null"},
                "manifest_digest": DIGEST, "program_digest": DIGEST, "config_digest": DIGEST,
                "definition": schema({"instrument": ID, "manifest": OBJ, "program": OBJ},
                                     ("instrument", "manifest", "program"))}
    properties = {**CAPITAL_COMMAND, "contract": schema(contract, contract)}
    return schema(properties, properties)


RISK_TARGET = {**CAPITAL_GRANT, "strategy_id": ID}
RISK_SELECT = {**RISK_TARGET, "command_id": ID, "reason":{"type":"string","minLength":1,"maxLength":512},
               "expected_revision": INT, "delegation_revision": POSITIVE_INT,
               "metric":{"enum":["daily_loss","drawdown_bps"]}, "value":CAPITAL_AMOUNT}
CAPITAL_ACTIONS = {"risk_select":"RISK_SELECT", "risk_status":"RISK_STATUS", "capital_allocate": "ALLOCATE", "capital_split": "SPLIT", "capital_top_up": "ADD_PRINCIPAL",
                   "capital_activate_contract": "ACTIVATE_CONTRACT",
                   "capital_preflight_contract": "PREFLIGHT", "capital_status": "STATUS"}
INTERVAL_EXECUTION = {
    "target": ID, "base": ID, "quote": ID, "fee_bps": {**INT, "maximum": 10000},
    "send_delay_ns": INT, "fill_visibility_ns": INT, "deadline_ns": POSITIVE_INT,
    "time_in_force": {"enum": ["FAK", "FOK"]},
    **{key: {"type": "string", "pattern": "^[0-9]{1,18}(?:[.][0-9]{1,8})?$"}
       for key in ("capital", "tick", "step", "min_qty", "min_notional", "max_order_notional")},
}

INVENTORY_TEMPLATE = schema({"inventory_target": schema({
    "strategy_id": ID, "strategy_version": ID, "source_binding": workbench.BINDING,
    "language": {"enum": ["PYTHON", "RUST_PROCESS", "RUST"]}, "source_sha256": DIGEST,
    "entry": workbench.AMOUNT, "exit": workbench.AMOUNT, "size": workbench.AMOUNT,
    "order_deadline_ns": {**INT, "minimum": 1}, "native_ioc": {"type": "boolean"},
}, ("strategy_id", "strategy_version", "source_binding", "language", "source_sha256",
    "entry", "exit", "size"))}, ("inventory_target",))


def inventory_composition(args):
    validate(INVENTORY_TEMPLATE, args)
    spec = args["inventory_target"]
    source = spec["source_binding"]
    fields = {"BOOK_SNAPSHOT": {"best_bid", "best_ask"}, "BOOK_DELTA": {"bids", "asks"}}.get(source["channel"])
    if (source["product"] != "SPOT" or not fields or source["required_depth"] < 1
            or not fields <= set(source["required_fields"])):
        raise BridgeError("INVALID_INVENTORY_SOURCE", "Select a Spot book snapshot or a two-sided book delta")
    if not 0 < Decimal(spec["entry"]) < Decimal(spec["exit"]) or Decimal(spec["size"]) <= 0:
        raise BridgeError("INVALID_INVENTORY_TARGET", "Require 0 < entry < exit and size > 0")
    options = {}
    if spec.get("native_ioc"):
        if "order_deadline_ns" not in spec:
            raise BridgeError("MISSING_ORDER_DEADLINE", "Native IOC requires order_deadline_ns")
        options["native_ioc"] = True
        if spec["language"] != "RUST":
            options["python_worker" if spec["language"] == "PYTHON" else "rust_worker"] = True
    execution = {k: source[k] for k in ("venue", "product", "instrument")}
    if spec.get("native_ioc") and source["venue"] == "binance-spot":
        execution["venue"] = "binance"
    inputs = {k: {"kind": "CONST", "value": spec[k]} for k in ("entry", "exit", "size")}
    inputs.update(bid={"kind": "BEST_BID"}, position={"kind": "POSITION"})
    callback = {"kind": "CUSTOM_STRATEGY", "name": "inventory_target", "version": 1,
                "language": spec["language"], "source_sha256": spec["source_sha256"],
                "inputs": inputs, "outputs": ["target"]}
    target = {"kind": "TARGET_POSITION_IOC", "price_offset_bps": 0,
              "quantity": {"kind": "STRATEGY_OUTPUT", "name": "target"}}
    return {
        **options,
        **{k: spec[k] for k in ("strategy_id", "strategy_version", "order_deadline_ns") if k in spec},
        "execution_scope": execution,
        "source_bindings": [source], "decision_triggers": [source["channel"]],
        "component_plan": {"plan_id": "raw-only", "instances": [], "edges": [], "max_nodes": 8, "max_depth": 4},
        "program": {"schema": "myrmeon-strategy-ir/1", "rules": [
            {"id": "custom", "when": {"kind": "ALWAYS"}, "action": callback},
            {"id": "trade", "when": {"kind": "ALWAYS"}, "action": target},
        ]},
    }


SCHEMAS = {
    "run_interval_series": schema({"spec":OBJ, "seconds":{"type":"integer","minimum":1,"maximum":86400},
        "command_id":ID}, ("spec","seconds","command_id")),
    "read_interval_series": schema({"run_id":DIGEST}, ("run_id",)),
    "run_interval_portfolio": schema({"spec": OBJ}, ("spec",)),
    "run_interval_backtest": schema({"plan_id": DIGEST, "datasets": array(schema(
        {"dataset_id": ID, "alias": ID, "sha256": DIGEST, "delta_dataset_id": ID, "delta_sha256": DIGEST}, ("dataset_id", "alias")), 1),
        "execution": schema({**INTERVAL_EXECUTION, "max_position_notional": INTERVAL_EXECUTION["capital"],
            "max_account_position_notional": INTERVAL_EXECUTION["capital"],
            "confirmed_position_basis": {"enum": ["SPOT_REFERENCE", "OUTCOME_FIFO_PUSD"]}}, INTERVAL_EXECUTION)}, ("plan_id", "datasets")),
    "read_interval_result": schema({"run_id": DIGEST, "section": {"enum": ["trace", "receipts", "orders", "fills", "events"]},
        "offset": INT, "limit": LIMIT}, ("run_id", "section")),
    "discover_polymarket_markets": schema({"cursor": {"type":"string"}, "limit": LIMIT, "closed": {"type":"boolean"},
                                          "query": {"type":"string", "minLength":1, "maxLength":200}}),
    "read_polymarket_book": schema({"market_id": ID, "outcome": {"type":"string","minLength":1}}, ("market_id","outcome")),
    "read_polymarket_trades": schema({"condition_id": ID, "cursor": {"type":"string"}, "limit": LIMIT}, ("condition_id",)),
    "list_datasets": schema({}),
    "get_dataset_quality": schema({"dataset_id": ID}, ("dataset_id",)),
    "read_market_history": schema({"dataset_id": ID, "expected_sha256": DIGEST, "start_ns": INT, "end_ns": INT, "offset": INT, "limit": LIMIT}, ("dataset_id",)),
    "get_market_snapshot": schema({"alias": ID, "instrument": ID, "venue": ID, "product": ID}),
    "list_market_captures": schema({"instrument": ID, "venue": ID, "limit": LIMIT}),
    "read_market_capture": schema({"key": {"type":"string", "pattern":"^[0-9a-f]{24}$"},
                                    "channel": ID, "start_ns": INT, "end_ns": INT, "limit": LIMIT}, ("key",)),
    "read_recent_market": schema({"key": {"type":"string", "pattern":"^[0-9a-f]{24}$"}, "channel": ID,
        "start_ns": INT, "end_ns": INT, "lookback_ns": {**INT, "minimum":1}, "after_raw_seq": INT,
        "limit": LIMIT, "max_bytes": {"type":"integer", "minimum":1, "maximum":8388608}}, ("key",)),
    "generate_contract": schema({
        "account": {"type":"string","pattern":"^[a-z0-9_-]{1,64}$"},
        "expires_at": {"type":"string","description":"ISO 8601 deadline with timezone"},
        "market": {"type":"object","oneOf":[
            schema({"market_id":ID,"outcome":ID}, ("market_id","outcome")),
            schema({"product":{"enum":["SPOT","PERP"]},"base":ID,"quote":ID,
                "initial_margin_bps":POSITIVE_INT,"maintenance_margin_bps":POSITIVE_INT},
                ("product","base","quote"))]},
        "limits": schema({**{k:{"type":"string"} for k in ("capital","max_order","max_position_notional")},
                          "inherit_account_limits":{"type":"boolean","const":True},
                          "fee_upper_bps":{"type":"integer","minimum":0,"maximum":10000}}),
        "execution_id":ID, "order":schema({"side":{"enum":["BUY","SELL"]},
            "order_type":{"enum":["GTC","FAK","FOK","LIMIT","MARKET"]},
            "time_in_force":{"enum":["GTC","IOC","FOK"]},"reduce_only":{"type":"boolean"},
            **{k:{"type":"string"} for k in ("price","quantity","total_pusd")}}, ("side","order_type")),
        "strategy":OBJ, "initial_allocation":{"type":"string"}, "wind_down":OBJ, "position_transfer":schema({"sources":array(schema({"source":ID,"quantity":{"type":"string"}},("source","quantity")),1,8)},("sources",)),
    }, ("account","market","limits","expires_at")),
    "propose_contract": schema({"contract":{"type":"object","additionalProperties":True}}, ("contract",)),
    "risk_select":schema(RISK_SELECT,RISK_SELECT),
    "risk_status":schema(RISK_TARGET,RISK_TARGET),
    "capital_status": schema({**CAPITAL_GRANT, "execution_id": ID}, CAPITAL_GRANT),
    "capital_allocate": schema({**CAPITAL_COMMAND, **CAPITAL_SPLIT_ITEM, "task_id": ID},
                               (*CAPITAL_COMMAND, *CAPITAL_SPLIT_ITEM, "task_id")),
    "capital_split": schema({**CAPITAL_COMMAND, "source_allocation_id": ID,
                              "allocations": array(schema(CAPITAL_SPLIT_ITEM, CAPITAL_SPLIT_ITEM), 2, 2)},
                            (*CAPITAL_COMMAND, "source_allocation_id", "allocations")),
    "capital_top_up": schema({**CAPITAL_COMMAND, "allocation_id": ID, "amount": CAPITAL_AMOUNT},
                             (*CAPITAL_COMMAND, "allocation_id", "amount")),
    "capital_preflight_contract": schema(CAPITAL_PREFLIGHT, (*CAPITAL_COMMAND, *CAPITAL_CONTRACT_IDENTITY, "kind", "strategy_request")),
    "capital_activate_contract": capital_activation(),
    "get_strategy_language": schema({}),
    "compose_strategy": {"type": "object", "oneOf": [INVENTORY_TEMPLATE, schema({"interval": OBJ}, ("interval",)), schema({
        "strategy_id": ID, "strategy_version": ID, "execution_scope": schema({"venue": ID, "product": {"enum": ["SPOT", "PERP", "PREDICTION_CLAIM"]}, "instrument": ID}, ("venue", "product", "instrument")),
        "source_bindings": array(OBJ, 1), "component_plan": OBJ, "plan_id": DIGEST, "program": OBJ,
        "decision_triggers": array(ID, 1), "native_ioc": {"type":"boolean"}, "python_worker":{"type":"boolean"}, "rust_worker":{"type":"boolean"}, "custom_sources":array(OBJ,1), "prediction_immediate_replay": {"type": "boolean"}, "order_deadline_ns": {"type":"integer","minimum":1,"maximum":2**63-1},
        "resource_limits": schema({**{k: {"type":"integer","minimum":1,"maximum":2**63-1} for k in ("max_state_bytes","max_memory_bytes","max_event_work")},
                                   "max_actions":{"type":"integer","minimum":1,"maximum":16}}),
    }, ("strategy_id", "strategy_version", "execution_scope", "source_bindings", "program", "decision_triggers"))]},
    "get_component_plan": schema({"plan_id": DIGEST}, ("plan_id",)),
    "get_paper_strategy": schema({"strategy_id": ID, "strategy_version": ID, "section": {"type":"string","enum": VIEWS}, "offset": INT, "limit": LIMIT}, ("strategy_id", "section")),
    "request_paper_activation": schema({"task_id":{"type":"string","pattern":"^task-[0-9a-f]{24}$"},
        "command_id":{"type":"string","pattern":"^[A-Za-z0-9][A-Za-z0-9._:-]{7,63}$"},
        "approval_ref":{"type":"string","pattern":"^[A-Za-z0-9][A-Za-z0-9._:/-]{7,127}$"}},("task_id","command_id")),
    "get_strategy_versions": schema({"strategy_id": ID}, ("strategy_id",)),
    "list_backtest_versions": schema({"strategy_id": ID, "strategy_version": ID, "manifest_digest": DIGEST}),
    "list_backtest_runs": schema({"before": schema({"created_at_ns": INT, "task_id": ID}, ("created_at_ns", "task_id")), "strategy_id": ID, "strategy_version": ID, "manifest_digest": DIGEST, "limit": LIMIT}),
    "prepare_backtest_data": schema({"dataset_ids": array(ID, 1)}, ("dataset_ids",)),
    "read_backtest_diagnostics": schema({"task_id": {"type":"string","pattern":"^task-[0-9a-f]{24}$"}}, ("task_id",)),
    "read_backtest_result": schema({"task_id": {"type":"string","pattern":"task-[0-9a-f]{24}"}, "field": ID, "offset": INT, "limit": {"type":"integer","minimum":1,"maximum":98304}}, ("task_id",)),
}
SCOPES = {
    "run_interval_series": ("research","data"), "read_interval_series": ("research","data"),
    "run_interval_portfolio": ("research", "data"),
    "run_interval_backtest": ("research", "data"), "read_interval_result": ("research", "data"),
    "discover_polymarket_markets": ("data",), "read_polymarket_book": ("data",), "read_polymarket_trades": ("data",),
    "list_datasets": ("data",), "get_dataset_quality": ("data",), "read_market_history": ("data",), "get_market_snapshot": ("data",),
    "list_market_captures": ("data",), "read_market_capture": ("data",), "read_recent_market": ("data",),
    "generate_contract": ("research",),
    "propose_contract": ("research",),
    "risk_select":("risk_select",), "risk_status":("risk_select",),
    "capital_status": ("capital_use",), "capital_allocate": ("capital_manage",), "capital_split": ("capital_manage",),
    "capital_top_up": ("capital_manage",),
    "capital_preflight_contract": ("capital_use",), "capital_activate_contract": ("capital_use",),
    "get_strategy_language": ("research",), "compose_strategy": ("research", "data"), "get_component_plan": ("research",),
    "request_paper_activation": ("deploy",), "get_paper_strategy": ("control",), "get_strategy_versions": ("control",), "read_backtest_result": ("research","data"),
    "read_backtest_diagnostics": ("research", "data"),
    "list_backtest_versions": ("research", "data"), "list_backtest_runs": ("research", "data"), "prepare_backtest_data": ("data",),
}
DESCRIPTIONS = {
    "run_interval_series": "[ANALYSIS] Start a public interval-series/1 SHADOW or isolated simulated PAPER run on request. Use a unique command_id per experiment. Reuse it unchanged for retries. Optional book_sources selects stream_only, freshest or snapshot_only per venue. No venue orders. See docs/interval-series.md.",
    "read_interval_series": "[ANALYSIS] Read status, observed coverage and cost comparison for your interval series run.",
    "run_interval_backtest": "[BACKTEST] Replay a saved interval plan on registered datasets. Map each source name via alias. Optional execution simulates share FAK/FOK or prediction total_pusd FAK/FOK buys in one virtual account. No live orders. Requires interval-enabled binaries. The isolated Paper process check in docs/interval.md is CLI-only and cannot be started by this tool.",
    "run_interval_portfolio": "[BACKTEST] Simulate a shared binary-outcome portfolio on an inline interval-portfolio/1 snapshot tape (examples/interval/portfolio.json). Returns a summary and run_id. Caller-provided simulation evidence only. No account or venue access.",
    "read_interval_result": "[BACKTEST] Read verified pages of decisions, risk receipts, simulated orders, fills or portfolio events for this principal's interval run.",
    "discover_polymarket_markets": "Browse or search public Polymarket markets and outcome assets. Use query for a market or event name, and keep the same filters when following next_cursor.",
    "read_polymarket_book": "Read the public order book for an exact Gamma market and outcome, including the source identity and receive time.",
    "read_polymarket_trades": "Read a Data API v2 page of reported historical trades for one condition. The origin identifies when the page became observable.",

    "list_datasets": "Discover recorded markets, symbols, typed fields and source bindings, available dataset IDs and simulated backtest execution targets.",
    "get_dataset_quality": "Inspect actual Rust-decoded coverage, sequence and cadence gaps, depth, unknown fields and registered archive integrity for one dataset. research_hints are advisory, never research or execution permissions.",
    "read_market_history": "Read paginated normalized market facts by inclusive available_at_ns interval, including source identity and continuity. BOOK_DELTA payloads retain the original per-price edits, including zero-quantity deletions. Absolute component fields use the pinned book after the same occurrence.",
    "get_market_snapshot": "Read the connected managed Paper Service's actual Reader facts and latest execution books. To read without a strategy alias, filter by instrument, venue or product.",
    "list_market_captures": "List existing Reader captures under the configured local data root, with their current observed status and archive verification.",
    "read_market_capture": "Read a bounded preview from a finalized, verified Reader archive. Filter by channel and inclusive venue occurrence times. For a running capture this does not supply recent history.",
    "read_recent_market": "Read a bounded live Raw window by local event availability time for a capture found with list_market_captures. Inspect freshness, actual time coverage, feed gaps and truncation. Use a fixed window and next_after_raw_seq for paging.",
    "generate_contract": "Build a draft only. Choose Polymarket market_id/outcome or Binance product/base/quote. Provide order and stable execution_id, or the exact compose_strategy request as strategy. For a ticket on an existing account use limits.inherit_account_limits=true and omit capital and position limits. Binance MARKET requires an explicit finite max_order, the payment cap for Spot buys. Other inherited tickets may omit max_order. Opening and strategy terms require max_order, capital for opening tickets and PERP, and max_position_notional for Binance. New cash strategies reserve available account funds per order by default under the reviewed task grant. Use initial_allocation for dedicated cash or position_transfer.sources for existing holdings. Existing books keep their funding mode. Each source uses a strategy ID (desk-tickets for manual holdings) and a quantity in shares or base units. The destination is the contract strategy. Amounts are decimal strings. Returns contract for propose_contract. No inbox write or trading.",
    "propose_contract": "[OPERATIONS] Write a draft to Agent proposals for user confirmation. Research scope. Pass myrmeon-manual-contract/1 or myrmeon-operation-proposal/1 with shared id, revision, operation (REDUCE_ONLY, CLOSE_AND_STOP, EMERGENCY_STOP or CANCEL with order and order_revision). No credentials or code files. For delegated execution use the scoped contract tools.",
    "risk_select":"[OPERATIONS] Select or tighten a delegated strategy threshold. Use the current revisions from risk_status. Requires independent risk_select authority. Cannot disable or unlock.",
    "risk_status":"[OPERATIONS] Read only the authorized strategy protection, valuation and revisions. Requires risk_select.",
    "capital_status": "Read the authorized task, allocation and account-liability status. Supply execution_id for a scoped single execution and receipt. Requires capital_use or capital_manage.",
    "capital_allocate": "Assign unspent authorized principal to a named, independent task and strategy allocation. Requires capital_manage.",
    "capital_split": "Divide an eligible existing allocation into strategy allocations for the same task. The native Service checks each limit. Requires capital_manage.",
    "capital_top_up": "Add principal from the original grant to an eligible allocation within its task limits. Requires capital_manage.",
    "capital_preflight_contract": "Check a composed strategy, exact market and existing allocation for a continuous contract under capital_use. Returns the exact arguments for activation. Preflight consumes no principal.",
    "capital_activate_contract": "Simulation only. For Live use propose_contract. Activate a preflighted continuous contract using its exact arguments and stable command ID under capital_use. Inspect worker and order status separately.",
    "get_strategy_language": "Learn the rule IR, manifest composition, configurable windows, source bindings, restoration and reviewed native component extension workflow.",
    "compose_strategy": "Pass only inventory_target for the Spot worker template or only interval for a read-only interval plan (see get_strategy_language). Otherwise build and validate a versioned native strategy from typed bindings, rules, optional order deadline and an inline or saved plan. An empty instance array runs zero indicators. Valid plans are saved by digest for reuse.",
    "get_component_plan": "Retrieve your validated, immutable reusable calculation plan by its SHA-256 identifier.",
    "get_paper_strategy": "Read native strategy assets, positions, orders, fills, fees, risk, performance, exceptions or decision traces. Performance reports gross_realized_pnl, realized_fees, funding_cashflow and net_realized_pnl in quote_asset. fees_paid_by_asset includes open inventory. Read unavailable_reasons when a net amount is null. Orders and fills page by row. Decisions accept a byte cursor.",
    "request_paper_activation": "Activate a previously installed Paper task after the actual Worker is ready. With the paper AI capability approval_ref may be omitted: the approval issued for its own installation is reused. The native service still checks the exact artifact, expected generation and command identity.",
    "get_strategy_versions": "Query current and superseded strategy installations and live session state from the authenticated Rust service.",
    "list_backtest_versions": "List locally validated or operator-registered strategy artifacts eligible for Backtest, with exact market and input bindings.",
    "list_backtest_runs": "List recent durable Backtest task IDs for the authenticated research principal.",
    "prepare_backtest_data": "Materialize explicitly selected, operator-registered public archives in the verified local cache. Uses dataset IDs and immutable checksum-pinned sources.",
    "read_backtest_diagnostics": "Read the current principal's Backtest lifecycle stages and bounded diagnostic codes. No reconciliation, report access or raw logs. A trace never proves completion.",
    "read_backtest_result": "Read a verified Rust report or one top-level field. Compare report_sha256 and report_size_bytes with get_task on every page. Large values use byte-offset base64 pages and a separate sha256 for reassembly.",
}

for module in (experiments, segments, studies):
    SCHEMAS.update(module.SCHEMAS)
    DESCRIPTIONS.update(module.DESCRIPTIONS)
    SCOPES.update({name: ("research", "data") for name in module.SCHEMAS})
SCHEMAS.update(workbench.SCHEMAS)
SCOPES.update(workbench.SCOPES)
DESCRIPTIONS.update(workbench.DESCRIPTIONS)

CUSTOM_SOURCE = {
    "channel":"CUSTOM", "role":"read_only",
    "compose_strategy":"Append custom_sources to the regular execution source_bindings. Each schema is resolved by the native Reader.",
    "required":["alias","instrument","authorized_scope","product","fields","freshness_ns"],
    "numeric_fields":["decimal","integer","boolean"], "archive_only_fields":["timestamp_ns","string","decimal_array","json"],
    "operand":{"kind":"RAW_FIELD","alias":"reference","field":"custom.decimal.score"},
}
LANGUAGE = {
    "inventory_target": "Pass inventory_target with strategy_id, strategy_version, source_binding (Spot BOOK_SNAPSHOT with best_bid and best_ask or BOOK_DELTA with bids and asks), language, source_sha256 and positive decimal strings entry < exit and size. Uses inventory_target v1 with TARGET_POSITION_IOC. Supply order_deadline_ns for Paper. For a Binance Spot live-compatible draft explicitly add native_ioc=true and a deadline. Verify mode_compat. Validation does not stage or run the worker.",
    "custom_source": CUSTOM_SOURCE,
    "manifest_schema": "myrmeon-strategy-manifest/2", "program_schema": "myrmeon-strategy-ir/1",
    "expressions": ["ALWAYS", "COMPARE", "AND", "OR", "NOT"], "comparisons": ["LT","LE","EQ","GE","GT"],
    "operands": ["RAW_FIELD", "COMPONENT", "LAST_PRICE", "BEST_BID", "BEST_ASK", "POSITION", "CASH_FREE", "BASE_FREE", "CONST", "STATE", "CALC", "ADAPTIVE_EMA", "ECONOMIC", "EXIT_ESTIMATE", "EXIT_SLICE", "RUST_CALL", "STRATEGY_OUTPUT", "SELECT"],
    "actions": ["NO_ORDER","BUY_IOC","SELL_ALL_IOC","SET_STATE","TARGET_POSITION_IOC","BUY_FAK_BUDGET","PLACE_NATIVE","PLACE_NATIVE_BOUND","PROTECT_POSITION_IOC","CUSTOM_STRATEGY"],
    "custom_strategy": "First unconditional rule. RUST uses the linked registry. PYTHON and RUST_PROCESS use a locally staged source or binary by SHA-256. Replay and Paper require MYRMEON_PAPER_CALLBACK_ROOT, Paper also requires order_deadline_ns. Use with_economic_events and IntentMenu for decision snapshots and bounded actions. Pinned operator composition requires matching python_worker or rust_worker and deadline. Never supply code, credentials, paths or commands.",
    "expression_shapes": {
        "ALWAYS": {}, "COMPARE": {"left":"operand", "op":"comparison", "right":"operand"},
        "AND": {"items":"array of expressions"}, "OR": {"items":"array of expressions"},
        "NOT": {"item":"expression"},
    },
    "operand_shapes": {
        "RUST_CALL": {"name":"compiled name","version":"positive integer","source_sha256":"from rust_functions", "inputs":"ordered operands, up to 16"},
        "STRATEGY_OUTPUT": {"name":"declared output of CUSTOM_STRATEGY"},
        "SELECT": {"when":"expression", "then":"operand or null", "else":"operand or null", "unknown":"unavailable"},
        "ADAPTIVE_EMA": {"register":"SET_STATE destination", "input":"operand", "period":"integer-valued operand", "max_period":"integer 1..10000"},
        "EXIT_SLICE": {"algorithm":"TWAP with slices, VWAP with profile, or ICEBERG","start_ns":"absolute inclusive","deadline_ns":"absolute exclusive","interval_ns":"positive","initial":"signed decimal position","lot":"positive decimal","clip":"maximum quantity","register":"SET_STATE time in decision seconds on each proposal","output":"unsigned reduction size, use only on the appropriate closing side"},
        "EXIT_ESTIMATE": {"field":["NET_QUOTE","FEES","IMPACT","COST"],"fee_bps":"required integer 0..10000, quote fee or prediction curve rate","coverage":"Full settled position at execution depth. Insufficient depth yields unknown."},
        "ECONOMIC": {"field":["POSITION_AVG_ENTRY_PRICE","POSITION_COST_BASIS","REALIZED_PNL","CASH_RESERVED","PROJECTED_POSITION","PENDING_NET_QUANTITY","OPEN_ORDER_QUANTITY","UNREALIZED_PNL","EXECUTION_SCOPE_EQUITY","EXIT_REQUESTED","DECISION_TIME_SECONDS","QUOTE_FEES_PAID","SETTLED_FUNDING","POSITION_HELD_SECONDS","POSITION_INITIAL_QUANTITY","POSITION_HIGH","POSITION_LOW","MAX_UNREALIZED_PNL","MIN_UNREALIZED_PNL"],"position_window":"From first observed position on complete decision events. Same-side resizing preserves extrema. Flat resets. Missing observations can invalidate the window."},
        "RAW_FIELD": {"alias":"source binding alias", "field":"field named in that binding's required_fields"},
        "COMPONENT": {"instance_id":"component plan instance ID"},
        "CONST": {"value":"fixed-point decimal string"},
        "STATE": {"name":"register name", "initial":"fixed-point decimal string"},
        "CALC": {"op":"arithmetic operator", "left":"operand", "right":"operand"},
    },
    "adaptive_execution": "For a pinned IOC-only Live or Live Controlled variant, recompose the same rules with native_ioc=true, exact venue and order_deadline_ns. Separate review and execution authority required. Prediction buys need a pUSD budget. See docs/capabilities/Strategy-and-learning.md.",
    "action_shapes": {
        "PROTECT_POSITION_IOC": {"stop":"absolute price operand", "take":"absolute price operand", "price_offset_bps":"integer 0..9999"},
        "PLACE_NATIVE_BOUND": {"base":"same fields as PLACE_NATIVE", "dynamic_term":{"field":["trigger_price","activation_price","callback_rate"], "min":"decimal string", "max":"decimal string", "value":"operand"}},
        "NO_ORDER": {}, "BUY_IOC": {"cash_bps":"integer", "price_offset_bps":"integer"},
        "SELL_ALL_IOC": {"price_offset_bps":"integer"},
        "SET_STATE": {"name":"register name", "value":"operand"},
        "TARGET_POSITION_IOC": {"quantity":"operand", "price_offset_bps":"integer"},
        "CUSTOM_STRATEGY": {"language":["RUST","PYTHON","RUST_PROCESS"],"name":"strategy id","version":"positive integer","source_sha256":"source file or standalone executable digest","inputs":"named operands, up to 64","outputs":"unique output names, 1..32","events":"omit for v1, true for PYTHON or RUST_PROCESS step/2. Use staged profile Replay. Event replies have empty outputs and checkpointed UTF-8 state up to 4096 bytes"},
        "BUY_FAK_BUDGET": {"total_pusd":"operand", "price_offset_bps":"integer"},
        "PLACE_NATIVE": {"side":"BUY or SELL", "price":"operand for orders with a fixed limit price", "quantity":"base units or shares operand", "total_pusd":"alternative pUSD budget operand for Polymarket FAK/FOK buys", "reduce_only":"optional boolean for Binance USD-M", "native_order":{"order_type":"venue order type", "trigger_price":"optional positive decimal string", "time_in_force":"optional venue value", "quote_order_qty":"optional decimal quote principal replacing quantity on Binance Spot MARKET buys", "quote_notional_limit":"optional decimal hard quote cap on eligible Binance Spot orders"}},
    },
    "shape_usage": "Each expression, operand and action is an object with a kind and the keys listed for that kind. Other listed operands take only kind.",
    "source_binding": {
        "schema":"myrmeon-source-binding/1",
        "identity_fields":["venue", "product", "instrument", "channel", "schema_version", "authorized_scope"],
        "alias":"Reference this exact alias in RAW_FIELD, SOURCE_FIELD and submit_backtest.datasets.",
        "required_fields":"List the raw fields the strategy reads from this source. Consult list_market_sources for compiled fields, units and channels, then list_datasets for the exact available binding.",
        "required_depth":"Minimum book levels needed by the strategy.",
        "freshness_ns":"Maximum usable age in logical nanoseconds. Zero requires the current cut.",
    },
    "component_source_field": {"kind":"SOURCE_FIELD", "alias":"spot-book", "field":"best_bid"},
    "decision_triggers": "List channel kinds, such as BOOK_SNAPSHOT or BOOK_DELTA, from the bound sources. A trigger determines when the program evaluates. RAW_FIELD operands select data by alias and field.",
    "rolling_components": "Use rolling@1 with one declared SOURCE_FIELD port plus window_ns (EVENT or AVAILABLE time) or window_events. COUNT uses visible source observations after the aggressor filter. Combine named rolling outputs with CALC and AND/OR. Use list_components for operations, resource limits and source fields. Time-based outputs advance at subsequent evaluation times even on another source's trigger.",
    "prediction_budget": "BUY_FAK_BUDGET(total_pusd, price_offset_bps) explicitly caps quote spend including fees. For 5% of available cash use CALC MUL(CASH_FREE, CONST 0.05), not CONST 5 (fixed pUSD) or TARGET_POSITION_IOC (shares). Replay rounds the total down to micro-pUSD. A declared min_notional applies to funded principal, min_qty at the limit; qty_step and max_qty are unsupported for budget Replay. On improved prices a larger number of outcome shares may be filled. Requires a funded prediction-claim manifest.",
    "native_execution": "PLACE_NATIVE requires an order_deadline_ns, a native adapter and independent strategy execution authorization. The deadline governs dispatch. An accepted resting or conditional order remains at the venue. For prediction Backtest, opt into prediction_immediate_replay during composition for a separate BACKTEST-only FAK/FOK projection. Include an explicit price_tick on the research target. Use total_pusd on buys and quantity on sells. No resting-order simulation. Use state or an occurrence-specific condition to avoid submitting a new order at each trigger.",
    "native_order_eligibility": {
        "binance-spot": {
            "order_types": ["LIMIT", "LIMIT_MAKER", "MARKET", "STOP_LOSS", "STOP_LOSS_LIMIT", "TAKE_PROFIT", "TAKE_PROFIT_LIMIT", "OCO", "OTO", "OTOCO"],
            "time_in_force": ["GTC", "IOC", "FOK"],
            "optional_fields": {"trailing_delta":"integer basis points", "iceberg_qty":"decimal base units", "self_trade_prevention_mode":"venue enum", "peg_price_type":"PRIMARY_PEG or MARKET_PEG", "peg_offset_type":"PRICE_LEVEL", "peg_offset_value":"integer level", "sor":"boolean", "strategy_id":"integer", "strategy_type":"integer"},
            "order_lists": {"leg":{"order_type":"venue enum", "price":"optional decimal limit", "time_in_force":"optional venue enum", "trigger_price":"optional decimal stop", "trailing_delta":"optional integer basis points", "iceberg_qty":"optional decimal base units"}, "OCO":["above", "below"], "OTO":["working", "working_qty", "pending", "pending_qty"], "OTOCO":["working", "working_qty", "above", "below", "pending_qty"], "size":"OCO uses one base quantity for both legs. OTO and OTOCO share the parent's side and use the summed working and pending quantities."},
            "unsupported": ["mixed-side OTO/OTOCO", "OPO/OPOCO", "quote-target market sells", "unbounded buy debit"],
        },
        "binance-usdm": {
            "order_types": ["LIMIT", "MARKET", "STOP", "STOP_MARKET", "TAKE_PROFIT", "TAKE_PROFIT_MARKET", "TRAILING_STOP_MARKET"],
            "time_in_force": ["GTC", "IOC", "FOK", "GTX", "GTD", "RPI"],
            "optional_fields": {"working_type":"MARK_PRICE or CONTRACT_PRICE", "price_protect":"boolean", "activation_price":"decimal", "callback_rate":"decimal percent", "price_match":"venue enum for a reduction", "good_till_date":"UTC milliseconds", "position_side":"BOTH or explicit LONG/SHORT in Hedge Mode", "self_trade_prevention_mode":"venue enum"},
            "estimated_opening": "MARKET and price_match openings require the operator-selected VISIBLE_BOOK_ESTIMATE policy for the exact instrument and strategy. Real fills may exceed the estimate.",
            "close_position": "For reducing STOP_MARKET or TAKE_PROFIT_MARKET, set close_position to true and omit quantity. The operator must approve the complete LONG or SHORT account side at trigger time.",
            "scope": "These order routes use the native venue. Simulated Paper and Backtest do not reproduce venue queueing or whole-side triggers.",
        },
        "polymarket": {
            "order_types": ["GTC", "GTD", "FAK", "FOK"],
            "optional_fields": {"expiration":"Unix seconds for GTD", "post_only":"boolean for GTC/GTD"},
            "size": "FAK/FOK buys use pUSD budgets. Other orders use outcome shares.",
        },
    },
    "state_transitions": "A STATE register has a name and fixed-point initial value. SET_STATE(name,value) advances it at the end of a trigger. All expressions on the same trigger see the previous register values; UNKNOWN inputs cannot create a target.",
    "arithmetic": {"kind":"CALC","op":["ADD","SUB","MUL","DIV","MIN","MAX"],"operands":["left","right"]},
    "target_position": "TARGET_POSITION_IOC(quantity,price_offset_bps) uses the signed difference from projected position for the execution instrument, including unsettled exposure. Native portfolio, risk, send authorization and STOP gates apply.",
    "state_example":{"id":"count","when":{"kind":"ALWAYS"},"action":{"kind":"SET_STATE","name":"ticks","value":{"kind":"CALC","op":"ADD","left":{"kind":"STATE","name":"ticks","initial":"0"},"right":{"kind":"CONST","value":"1"}}}},
    "example_rule": {"id":"observe-positive-bid","when":{"kind":"COMPARE","left":{"kind":"RAW_FIELD","alias":"spot-book","field":"best_bid"},"op":"GT","right":{"kind":"CONST","value":"0"}},"action":{"kind":"NO_ORDER"}},
    "example_compound_rule": {"id":"observe-either-side", "when":{"kind":"AND", "items":[
        {"kind":"OR", "items":[
            {"kind":"COMPARE", "left":{"kind":"RAW_FIELD", "alias":"spot-book", "field":"best_bid"}, "op":"GT", "right":{"kind":"CONST", "value":"0"}},
            {"kind":"COMPARE", "left":{"kind":"RAW_FIELD", "alias":"spot-book", "field":"best_ask"}, "op":"GT", "right":{"kind":"CONST", "value":"0"}},
        ]},
        {"kind":"NOT", "item":{"kind":"COMPARE", "left":{"kind":"CONST", "value":"1"}, "op":"EQ", "right":{"kind":"CONST", "value":"0"}}},
    ]}, "action":{"kind":"NO_ORDER"}},
    "empty_plan": {"plan_id":"raw-only","instances":[],"edges":[],"max_nodes":8,"max_depth":4},
    "indicator_windows":"Set the registered component parameters, such as ema.standard.period, on each instance. Set source freshness_ns on each binding and order_deadline_ns on each strategy.",
    "visibility":"Only inputs visible by available_at_ns may inform decisions. Missing, stale and invalid operands evaluate to UNKNOWN. A comparison can create an action only when it is TRUE on a declared decision trigger.",
    "restoration":"Bind the exact manifest, plan, versioned component descriptors/state schema and accepted decision cursor. A new reviewed version requires explicit restore or approved rewarm and a fresh Paper approval.",
    "extensions":"Compose registered components into a validated DAG and reuse its plan_id. For a new primitive implement the Rust ComponentFactory/CalculationComponent traits supported by the pinned source, register the factory in strategy/builtins.rs and rebuild the reviewed binary. The registry descriptor publishes inputs, output, precision, warmup and recovery. Run the same artifact in replay and Paper.",
    "numeric_context":"exact-fixed-1e-8",
}
FIELD_MEANINGS = {"best_bid":"Highest visible bid price","best_ask":"Lowest visible ask price","mid":"Midpoint of visible best bid and ask","spread":"Best ask minus best bid","bid_depth":"Sum of displayed bid quantities to the configured depth","ask_depth":"Sum of displayed ask quantities to the configured depth","imbalance":"(bid depth - ask depth) / (bid depth + ask depth)","last_trade_price":"Price on the selected trade stream","trade_qty":"Quantity of this individual or aggregate print on the selected stream","aggregate_trade_qty":"Quantity of a confirmed aggregate print. Legacy prints with unspecified granularity do not supply this field.","close":"Close price of the recorded observation","volume":"Quantity for that observation, if provided","mark_price":"Reported perpetual mark price","index_price":"Reported underlying index price","funding_rate":"Reported funding rate, visible when the event is available","open_interest":"Reported outstanding contract quantity"}

class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, request, fp, code, msg, headers, newurl):
        return None


class Product:
    def __init__(self, catalog_path: Path, state: Path, bridge, principal: str, control_path: Path):
        self.catalog_path = catalog_path
        self.state = state
        self.bridge = bridge
        self.principal = principal
        self.control_path = control_path

    def _catalog(self):
        try:
            doc = json.loads(self.catalog_path.read_text(encoding="utf-8-sig"))
        except (OSError, ValueError) as error:
            raise BridgeError("CATALOG_UNAVAILABLE", "Configured research catalog cannot be read") from error
        if doc.get("schema") != "myrmeon-research-catalog/1":
            raise BridgeError("CATALOG_INVALID", "Research catalog schema is invalid")
        return workbench.merge_catalog(self, doc)

    def _find(self, group, identity):
        rows = [v for v in self._catalog().get(group, []) if v.get("id") == identity]
        if len(rows) != 1:
            raise BridgeError("UNKNOWN_CATALOG_ID", identity)
        return rows[0]

    def _path(self, name):
        path = Path(name)
        return path if path.is_absolute() else self.catalog_path.parent / path

    def _native(self, action, args):
        return self.bridge.run_json(self.bridge.replay_bin, ["--research"], canonical_json({**args,"action":action}), label="myrmeon-replay research")["json"]

    def _history(self, args):
        item = self._find("datasets", args["dataset_id"])
        if "sha256" in item:
            path, _ = self._snapshot(item)
        else:
            path = self._available_source(item)
        expected = args.get("expected_sha256")
        if expected:
            # The registered input must still match the run. Decode the immutable
            # snapshot originally pinned by the replay, never a caller-supplied path.
            pinned = self._input_path(expected)
            if item["feed"]["format"] == PARQUET_FORMAT:
                pinned = pinned.with_suffix(".parquet")
            if not pinned.is_file() or sha256_file(path) != expected or sha256_file(pinned) != expected:
                raise BridgeError("DATASET_SEAL_MISMATCH", item["id"])
            path = pinned
        feed = {**item["feed"], "binding": item["binding"], "path": str(path)}
        timing = {key: item[key] for key in ("expected_interval_ns", "archive_visibility_delay_ns") if key in item}
        data = self._native("history", {**args, "feed":feed, **timing, "offset":args.get("offset",0), "limit":args.get("limit",25)})
        data["dataset_id"] = item["id"]
        data["archive_quality"] = self._archive(item, path)
        return data

    def _archive(self, item, source):
        path = item.get("archive_quality_file")
        if not path:
            return {"status":"NO_ARCHIVE_ATTESTATION", "provenance":item["feed"]["provenance"]}
        try:
            attestation = json.loads(self._path(path).read_text(encoding="utf-8-sig"))
            if attestation["schema"] != "myrmeon-dataset-archive-quality/1" or attestation["dataset_sha256"] != sha256_file(source):
                raise ValueError("source identity mismatch")
            quality=attestation["archive"]
            if not isinstance(quality,dict) or quality.get("integrity") not in ("COMPLETE","INCOMPLETE","UNVERIFIED","DEGRADED","GAP"):
                raise ValueError("unknown archive integrity")
        except (KeyError, ValueError, OSError) as error:
            raise BridgeError("ARCHIVE_IDENTITY_UNVERIFIED", item["id"]) from error
        return {key:quality[key] for key in ("schema","integrity","complete","session","expected_range","unwritten_ranges","residual_range","close_error","readback") if key in quality}

    def _input_path(self, digest):
        return self.state / "inputs" / (digest + ".data")

    def _download_spec(self, item):
        spec = item.get("download")
        if spec is None:
            return None
        try:
            url, digest, size = spec["url"], spec["sha256"], spec["size_bytes"]
            parsed = urlsplit(url)
            if (parsed.scheme != "https" or not parsed.hostname or parsed.username or parsed.password
                    or parsed.fragment or not re.fullmatch("[a-f0-9]{64}", digest)
                    or type(size) is not int or size <= 0):
                raise ValueError
            return url, digest, size
        except (KeyError, TypeError, ValueError):
            raise BridgeError("INVALID_DATASET_DOWNLOAD", item["id"])

    def _dataset_summary(self, item):
        row = {"dataset_id": item["id"], "label": item.get("label", item["id"]),
               "binding": item["binding"], "format": item["feed"]["format"],
               "provenance": item["feed"]["provenance"], "availability": self._source_status(item)}
        # Advertise only the registered identity. Discovery never reads or downloads the data.
        pin = item.get("sha256")
        if item.get("download") is None and isinstance(pin, str) and re.fullmatch("[a-f0-9]{64}", pin):
            row["sha256"] = pin
        return row

    def _source_status(self, item):
        spec = self._download_spec(item)
        if spec is not None:
            _, digest, _ = spec
            return "CACHE_PRESENT" if self._input_path(digest).is_file() else "DOWNLOAD_AVAILABLE"
        path = item.get("path")
        return "LOCAL_AVAILABLE" if path and self._path(path).is_file() else "MISSING"

    def _available_source(self, item):
        spec = self._download_spec(item)
        if spec is None:
            if self._source_status(item) != "LOCAL_AVAILABLE":
                raise BridgeError("DATASET_UNREADABLE", item["id"])
            path = self._path(item["path"])
            if "sha256" in item:
                expected = item["sha256"]
                try:
                    if not isinstance(expected, str) or not re.fullmatch(r"[a-f0-9]{64}", expected) or sha256_file(path) != expected:
                        raise BridgeError("DATASET_SEAL_MISMATCH", item["id"])
                except OSError as error:
                    raise BridgeError("DATASET_UNREADABLE", item["id"]) from error
            return path
        _, digest, _ = spec
        path = self._input_path(digest)
        try:
            if path.is_file() and sha256_file(path) == digest:
                return path
        except OSError:
            pass
        raise BridgeError("DATASET_NOT_CACHED", item["id"])

    def _materialize(self, item):
        spec = self._download_spec(item)
        if spec is None:
            _, digest = self._snapshot(item)
            return {"dataset_id": item["id"], "availability": "LOCAL_SNAPSHOT", "sha256": digest}
        url, digest, size = spec
        try:
            self._available_source(item)
            return {"dataset_id": item["id"], "availability": "VERIFIED_CACHE", "sha256": digest}
        except BridgeError as error:
            if error.code != "DATASET_NOT_CACHED":
                raise
        target = self._input_path(digest)
        target.parent.mkdir(parents=True, exist_ok=True)
        name = None
        try:
            with tempfile.NamedTemporaryFile(dir=target.parent, delete=False) as out:
                name = out.name
                received, observed = 0, hashlib.sha256()
                request = Request(url, headers={"Accept": "application/octet-stream"})
                with build_opener(NoRedirect()).open(request, timeout=20) as response:
                    for chunk in iter(lambda: response.read(1 << 20), b""):
                        received += len(chunk)
                        if received > size:
                            raise BridgeError("DATASET_DOWNLOAD_SIZE_MISMATCH", item["id"])
                        observed.update(chunk)
                        out.write(chunk)
                out.flush()
                os.fsync(out.fileno())
            if received != size or observed.hexdigest() != digest:
                raise BridgeError("DATASET_DOWNLOAD_IDENTITY_MISMATCH", item["id"])
            os.replace(name, target)
        except OSError as error:
            raise BridgeError("DATASET_DOWNLOAD_UNAVAILABLE", item["id"]) from error
        finally:
            if name:
                Path(name).unlink(missing_ok=True)
        return {"dataset_id": item["id"], "availability": "DOWNLOADED_AND_VERIFIED", "sha256": digest}

    def _backtest_artifacts(self, ledger):
        rows = {}
        def add(request, provenance, manifest_digest=None, registered=None):
            if not isinstance(request, dict):
                return
            manifest = request.get("manifest") or {}
            if (not isinstance(manifest, dict) or "BACKTEST" not in (manifest.get("mode_compat") or [])
                    or not isinstance(request.get("execution_scope"), dict)
                    or not isinstance(manifest.get("source_bindings"), list)
                    or not isinstance(manifest.get("strategy_id"), str)
                    or not isinstance(manifest.get("strategy_version"), str)):
                return
            reference = sha256_text(canonical_json(request))
            # An artifact can be registered again under an old label. Use
            # evidence from the exact reference, never its file mtime or label.
            if type(registered) is not int or not 0 < registered <= 2**63 - 1:
                registered = None
            previous = rows.get(reference)
            if previous and (registered or 0, provenance) <= (previous[3] or 0, previous[1]):
                return
            if manifest_digest is None:
                validated = self.bridge.validate_manifest(request)
                if not validated.get("ok") or not validated.get("deterministic"):
                    return
                manifest_digest = next(value["sha256"] for value in validated["digests"]["values"]
                                       if value["name"] == "manifest")
            rows[reference] = (request, provenance, manifest_digest, registered)
        for row in self._catalog().get("strategies", []):
            try:
                add(json.loads(self._path(row["path"]).read_text(encoding="utf-8-sig")), "OPERATOR_CATALOG",
                    registered=row.get("registered_at_ns"))
            except (KeyError, OSError, TypeError, ValueError):
                continue
        for path in (self.state / "backtest-versions").glob("*.json"):
            try:
                stored = json.loads(path.read_text(encoding="utf-8"))
                request = stored.get("request", stored)
                if path.stem == sha256_text(canonical_json(request)):
                    add(request, "VALIDATED_COMPOSITION", stored.get("manifest_digest"), stored.get("registered_at_ns"))
            except (OSError, ValueError):
                continue
        for task in ledger.iter_tasks():
            if task.get("principal") == self.principal and task.get("task_type") == "STRATEGY_PLAN" and task.get("manifest_digest"):
                # The task is created after validation, before deployment.
                add(task.get("request"), "VALIDATED_SUBMISSION", task["manifest_digest"], task.get("created_at_ns"))
        return rows

    @staticmethod
    def _backtest_identity_matches(row, args):
        return all(key not in args or row.get(key) == args[key]
                   for key in ("strategy_id", "strategy_version", "manifest_digest"))

    def _view(self, args):
        content=canonical_json(args)
        path=self.state/"views"/(sha256_text(content)+".json")
        atomic_write_text(path,content)
        raw=self.bridge.control(self.control_path,"strategy-view",request_path=path)
        reply=raw.get("reply") or {}
        if reply.get("status")!="OK":
            raise BridgeError("VIEW_UNAVAILABLE",reply.get("reason") or "Paper management service unavailable")
        return reply

    def _paper_activation(self, args, ledger):
        tool = "request_paper_activation"
        task_id = args["task_id"]
        command_id = args["command_id"]
        task = ledger.get_task(task_id)
        if (not task or task.get("principal") != self.principal
                or task.get("task_type") != "STRATEGY_PLAN" or not task.get("install_id")
                or str(task.get("mode", "PAPER")).upper() != "PAPER"):
            raise BridgeError("INSTALL_TASK_REQUIRED", "An installed Paper task owned by this principal is required")
        expected = {key: task[key] for key in ("strategy_id", "strategy_version", "manifest_digest", "install_id")}
        approval_ref = args.get("approval_ref") or task.get("paper_approval_ref")
        if not isinstance(approval_ref, str) or not approval_ref:
            raise BridgeError("APPROVAL_REF_REQUIRED", "No approval handle is available for this Paper task")
        approval_hash = sha256_text(approval_ref)
        digest = ledger.payload_digest({
            "principal": self.principal, "task_id": task_id, "approval_ref_sha256": approval_hash,
        })
        # The installation already consumed its approval. The activation intent
        # binds the supplied reference by digest without consuming it again.
        begin = ledger.begin(tool, command_id, digest, EFFECT_CONTROL, task_id)
        if begin.status in ("REPLAY", "UNCERTAIN"):
            receipt = begin.receipt
            if not receipt.get("ok"):
                raise BridgeError(receipt["error"], receipt["detail"])
            reply = receipt.get("control_reply")
            result = {"task_id": task_id, "command_id": command_id, "current": reply}
            if not isinstance(reply, dict) or receipt.get("result_digest") != ledger.payload_digest(result):
                raise BridgeError("ACTIVATION_RECEIPT_INVALID", "Saved activation response does not verify")
            return result
        if begin.status == "CONFLICT":
            raise BridgeError("IDEMPOTENCY_CONFLICT", "this command_id was already accepted with a different payload")
        if begin.status == "IN_FLIGHT":
            raise BridgeError("COMMAND_IN_FLIGHT", "another server process holds this activation command")
        if begin.status != "PROCEED":
            raise BridgeError("ACTIVATION_LEDGER_ERROR", f"Unexpected activation intent status: {begin.status}")

        try:
            query = self.call("get_strategy_versions", {"strategy_id": task["strategy_id"]}, ledger)
            current = next((row for row in query["strategies"] if all(row.get(k) == v for k, v in expected.items())), None)
            if not current or current["stage"] not in ("WORKER_READY", "ACTIVE") or not current["worker_ready"]:
                raise BridgeError("STRATEGY_NOT_READY", "Current Worker does not hold this installation")
            if approval_hash != current.get("approval_hash"):
                raise BridgeError("APPROVAL_MISMATCH", "Supply the external grant that approved this installation")
        except BridgeError as error:
            ledger.commit(tool, command_id, digest, effect_kind=EFFECT_CONTROL,
                          effect_state="REJECTED", ok=False, task_id=task_id,
                          error=error.code, detail=error.detail)
            raise

        command = "resume-" + sha256_text(canonical_json([self.principal, command_id]))
        document = {"schema": "myrmeon-strategy-activate-request/1", "control_protocol": "myrmeon-strategy-control/1",
                    "lifecycle_command_id": command, "expected_auth_generation": current["generation"],
                    "strategy_id": task["strategy_id"], "strategy_version": task["strategy_version"],
                    "manifest_digest": task["manifest_digest"], "no_inherited_positions": True,
                    "production_execution": False}
        path = self.state / "lifecycle" / (sha256_text(canonical_json(document)) + ".activate.json")
        atomic_write_text(path, canonical_json(document))
        dispatch = self.bridge.control(self.control_path, "activate-strategy", approval_ref,
                                       strategy=task["strategy_id"], request_path=path,
                                       expected_generation=current["generation"], command_id=command)
        reply = dispatch.get("reply")
        if not isinstance(reply, dict):
            ledger.commit(tool, command_id, digest, effect_kind=EFFECT_CONTROL,
                          effect_state="UNCERTAIN_EFFECT", ok=False, task_id=task_id,
                          error="UNSAFE_RETRY_REFUSED",
                          detail="Activation returned no trusted reply; verify the current strategy status")
            raise BridgeError("ACTIVATION_REFUSED", "Service did not acknowledge an active session")
        if not dispatch.get("ok") or reply.get("status") != "ACTIVE" or reply.get("active") is not True:
            error = BridgeError("ACTIVATION_REFUSED", reply.get("reason") or "Service did not acknowledge an active session")
            ledger.commit(tool, command_id, digest, effect_kind=EFFECT_CONTROL,
                          effect_state="DISPATCHED", ok=False, task_id=task_id,
                          error=error.code, detail=error.detail)
            raise error
        result = {"task_id": task_id, "command_id": command_id, "current": reply}
        ledger.commit(tool, command_id, digest, effect_kind=EFFECT_CONTROL, effect_state="DISPATCHED",
                      ok=True, task_id=task_id, result_digest=ledger.payload_digest(result),
                      extra={"control_reply": reply})
        return result

    def interval(self, plan=None):
        binary = self.bridge.components_bin.with_name("interval" + self.bridge.components_bin.suffix)
        if plan is None and not binary.is_file():
            return {"available": False, "requires": "interval example with feature interval"}
        mode = "catalog" if plan is None else "compile"
        content = None if plan is None else canonical_json(plan)
        if content and len(content.encode("utf-8")) > 1_000_000:
            raise BridgeError("INTERVAL_SIZE", "Interval plan exceeds 1000000 bytes")
        result = self.bridge.run_json(binary, [mode], content,
                                      label="interval " + mode)["json"]
        if result.get("schema") != "myrmeon-interval/1" or result.get("send") is not False:
            raise BridgeError("INTERVAL_SCHEMA", "Unexpected interval binary")
        return result

    def _interval_run(self, args, ledger):
        saved = self.call("get_component_plan", {"plan_id": args["plan_id"]}, ledger)
        plan = saved.get("interval")
        if not plan:
            raise BridgeError("INTERVAL_PLAN_REQUIRED", args["plan_id"])
        selected = {v["alias"]: v for v in args["datasets"]}
        if len(selected) != len(args["datasets"]) or selected.keys() != plan["sources"].keys():
            raise BridgeError("INTERVAL_BINDING", "Supply exactly one dataset per plan source")
        feeds, inputs = {}, {}
        def resolve(dataset_id, expected):
            item = self._find("datasets", dataset_id)
            path, digest = self._snapshot(item)
            if expected is not None and expected != digest:
                raise BridgeError("DATASET_SEAL_MISMATCH", item["id"])
            quality = self._archive(item, path)
            if quality.get("integrity", "COMPLETE") != "COMPLETE" or quality.get("complete") is False:
                raise BridgeError("DATA_QUALITY_NOT_ACCEPTED", item["id"])
            info = {"dataset_id": item["id"], "sha256": digest,
                             "archive": quality.get("integrity", quality.get("status"))}
            feed = {"feed": {**item["feed"], "binding": item["binding"], "path": str(path)},
                            **{k: item[k] for k in ("expected_interval_ns", "archive_visibility_delay_ns") if k in item}}
            return feed, info

        for alias, choice in selected.items():
            feeds[alias], inputs[alias] = resolve(choice["dataset_id"], choice.get("sha256"))
            if "delta_dataset_id" in choice:
                feeds[alias]["delta"], inputs[alias]["delta"] = resolve(choice["delta_dataset_id"], choice.get("delta_sha256"))
            elif "delta_sha256" in choice:
                raise BridgeError("INTERVAL_BINDING", "delta_sha256 needs a delta dataset")
        request = {"feeds": feeds, "plan": plan}
        if "execution" in args:
            request["execution"] = args["execution"]
        binary = sha256_file(self.bridge.replay_bin)
        result = self._native("interval", request)
        if result.get("schema") != "myrmeon-interval-replay/1" or sha256_file(self.bridge.replay_bin) != binary:
            raise BridgeError("INTERVAL_IDENTITY", "Unexpected replay output or changed binary")
        result.update(inputs=inputs, plan_id=args["plan_id"], replay_sha256=binary)
        text = canonical_json(result)
        run_id = sha256_text(text)
        atomic_write_text(self.state/"interval-runs"/(run_id+".json"), text)
        sim = result.get("simulation", {})
        return {"run_id": run_id, "plan_id": args["plan_id"], "datasets": inputs, "ticks": result["ticks"],
                "quality": result["quality"], "mode": "SIMULATION" if sim else "SIGNALS_ONLY",
                "execution": result.get("execution"), "receipts": len(result["receipts"]),
                "orders": len(sim.get("orders", [])), "summary": sim.get("summary"), "fees": sim.get("fees"),
                "ledger": sim.get("ledger"), "replay_sha256": binary}

    def _interval_portfolio(self, args):
        spec = args["spec"]
        if (spec.get("schema") != "interval-portfolio/1"
                or spec.get("action", "interval_portfolio") != "interval_portfolio"):
            raise BridgeError("INTERVAL_SCHEMA", "Expected an inline interval-portfolio/1 simulation")
        spec = {**spec, "action": "interval_portfolio"}
        if len(canonical_json(spec).encode("utf-8")) > 2_000_000:
            raise BridgeError("INTERVAL_CAPACITY", "Inline portfolio exceeds 2,000,000 bytes")
        binary = sha256_file(self.bridge.replay_bin)
        result = self._native("interval_portfolio", spec)
        if (result.get("schema") != "interval-portfolio-result/1"
                or result.get("simulation_only") is not True or not isinstance(result.get("events"), list)
                or sha256_file(self.bridge.replay_bin) != binary):
            raise BridgeError("INTERVAL_IDENTITY", "Unexpected portfolio output or changed binary")
        result.update(replay_sha256=binary, evidence="CALLER_SUPPLIED_SIMULATION", request=spec)
        text = canonical_json(result)
        identity = sha256_text(text)
        atomic_write_text(self.state/"interval-runs"/(identity+".json"), text)
        return {**{k: v for k, v in result.items() if k not in ("events", "request")},
                "run_id": identity, "event_count": len(result["events"])}

    def _interval_page(self, args):
        identity = args["run_id"]
        if not re.fullmatch("[a-f0-9]{64}", identity):
            raise BridgeError("INTERVAL_IDENTITY", "Expected SHA-256")
        try:
            text = (self.state/"interval-runs"/(identity+".json")).read_text(encoding="utf-8")
        except OSError as error:
            raise BridgeError("INTERVAL_RUN_NOT_FOUND", identity) from error
        if sha256_text(text) != identity:
            raise BridgeError("INTERVAL_RESULT_CHANGED", identity)
        doc = json.loads(text)
        section = args["section"]
        portfolio = doc.get("schema") == "interval-portfolio-result/1"
        if portfolio != (section == "events"):
            raise BridgeError("INTERVAL_SECTION", "Use events only for portfolio runs")
        rows = (doc if section in ("receipts", "trace", "events") else doc.get("simulation", {})).get(section)
        if rows is None:
            raise BridgeError("SIGNALS_ONLY", "This run did not simulate orders")
        start = args.get("offset", 0)
        end = start + args.get("limit", 10)
        return {"run_id": identity, "section": section, "total": len(rows), "rows": rows[start:end],
                "next_offset": end if end < len(rows) else None}

    def _public_series(self, args):
        import subprocess
        import sys
        owner = sha256_text(self.principal)
        root = self.state / "public-series" / owner
        if "command_id" in args:
            spec = args["spec"]
            seconds = args["seconds"]
            if (spec.get("schema") != "interval-series/1" or spec.get("mode") not in ("SHADOW", "PAPER")
                    or type(seconds) is not int or not 1 <= seconds <= 86400
                    or any(k in spec for k in ("series_authority", "venue", "token", "credentials", "execution_authorizations"))):
                raise BridgeError("INTERVAL_SCOPE", "Only public SHADOW or simulated PAPER")
            body = canonical_json(args)
            if len(body.encode()) > 1000000:
                raise BridgeError("INTERVAL_SIZE", "Series request exceeds 1000000 bytes")
            identity = sha256_text(args["command_id"])
            folder = root / identity
            binary = self.bridge.components_bin.with_name("myrmeon-strategy-worker" + self.bridge.components_bin.suffix)
            helper = Path(__file__).resolve().parents[1]/"tools"/"research"/"interval_summary.py"
            if not binary.is_file() or not helper.is_file():
                raise BridgeError("INTERVAL_UNAVAILABLE", "Missing interval runner or summary utility")
            try:
                folder.mkdir(parents=True, exist_ok=False)
            except FileExistsError:
                if not (folder/"request.json").is_file() or (folder/"request.json").read_text(encoding="utf-8") != body:
                    raise BridgeError("INTERVAL_CONFLICT", "Command ID already reserved or payload changed")
            else:
                atomic_write_text(folder/"request.json", body)
                atomic_write_text(folder/"spec.json", canonical_json(spec))
                with (folder/"runner.log").open("wb") as log:
                    subprocess.Popen([sys.executable, "-I", str(helper), "--run-public", str(binary.resolve()),
                                      str(folder.resolve()), str(seconds)], stdin=subprocess.DEVNULL,
                                     stdout=log, stderr=log, creationflags=getattr(subprocess,"CREATE_NO_WINDOW",0))
        else:
            identity=args["run_id"]
            if not re.fullmatch("[a-f0-9]{64}",identity):
                raise BridgeError("INTERVAL_IDENTITY","Expected SHA-256")
            folder=root/identity
        if not (folder/"request.json").is_file():
            raise BridgeError("INTERVAL_RUN_NOT_FOUND",identity)
        result=folder/"result.json"
        return {"run_id":identity,"directory":str(folder), **(json.loads(result.read_text(encoding="utf-8"))
                if result.is_file() else {"status":"PENDING_OR_INTERRUPTED"})}

    def call(self, name, args, ledger):
        if name in ("run_interval_series","read_interval_series"):
            return self._public_series(args)
        if name == "run_interval_portfolio":
            return self._interval_portfolio(args)
        if name == "run_interval_backtest":
            return self._interval_run(args, ledger)
        if name == "read_interval_result":
            return self._interval_page(args)
        for module in (experiments, segments, studies):
            if name in module.SCHEMAS:
                return module.call(self, name, args, ledger)
        if name in workbench.SCHEMAS:
            return workbench.call(self, name, args, ledger)
        if name in ("discover_polymarket_markets", "read_polymarket_book", "read_polymarket_trades"):
            return polymarket.call(name, args, self.bridge)
        if name=="list_datasets":
            cat=self._catalog()
            return {"datasets":[self._dataset_summary(i) for i in cat["datasets"]],
                    "targets":[{"target_id":t["id"],"execution_scope":t["execution_scope"],"mode":"BACKTEST","base":t["base"],
                                "quote":t["quote"],"default_capital":t["allocation"]["amount"],"capital_cap":t["allocation"]["amount"],
                                **{k:t[k] for k in ("price_tick","min_qty","min_notional") if k in t}} for t in cat["targets"]]}
        if name=="list_backtest_versions":
            groups = {}
            for ref,(request,provenance,digest,registered) in self._backtest_artifacts(ledger).items():
                manifest=request["manifest"]
                row = {"strategy_ref":ref,"strategy_id":manifest["strategy_id"],"manifest_digest":digest,
                        "strategy_version":manifest["strategy_version"],"execution_scope":request["execution_scope"],
                        "source_bindings":manifest["source_bindings"],"origin":provenance}
                row["registered_at_ns"] = str(registered) if registered else None
                groups.setdefault(row["strategy_id"], []).append(row)
            versions = []
            for strategy_id in sorted(groups):
                group = sorted(groups[strategy_id],
                               key=lambda r: (-int(r["registered_at_ns"] or 0), r["strategy_ref"]))
                # Compute the verdict before a version filter can hide a newer
                # registration. A tie at the top does not prove which came last.
                known = all(r["registered_at_ns"] for r in group) and (
                    len(group) == 1 or group[0]["registered_at_ns"] != group[1]["registered_at_ns"])
                for index, row in enumerate(group):
                    row["latest_registration"] = (index == 0) if known else None
                    if self._backtest_identity_matches(row, args):
                        versions.append(row)
            return {"versions": versions}
        if name=="list_backtest_runs":
            keys=("task_id","strategy_id","strategy_version","manifest_digest","execution_scope","state",
                  "created_at_ns","research_window","initial_capital","quote_asset")
            def position(row):
                return (row.get("created_at_ns") or 0, row["task_id"])
            before = position(args["before"]) if "before" in args else None
            limit = args.get("limit", 25)
            tasks = (row for row in ledger.iter_tasks() if row.get("principal") == self.principal
                     and row.get("task_type") == "BACKTEST" and self._backtest_identity_matches(row, args)
                     and (before is None or position(row) < before))
            page = heapq.nlargest(limit + 1, tasks, key=position)
            next_page = None
            if len(page) > limit:
                created, task_id = position(page[limit - 1])
                next_page = {"created_at_ns": created, "task_id": task_id}
            return {"runs": [{**{key: row.get(key) for key in keys}, **backtest_presentation(row)}
                             for row in page[:limit]], "before": next_page}
        if name=="prepare_backtest_data":
            return {"inputs":[self._materialize(self._find("datasets",dataset_id))
                               for dataset_id in dict.fromkeys(args["dataset_ids"])]}
        if name=="get_dataset_quality":
            page=self._history({**args,"limit":0})
            return {**page, "research_hints":workbench.research_hints(page)}
        if name=="read_market_history":
            return self._history(args)
        if name=="get_strategy_language":
            registry = self._native("rust_functions", {})
            return {**LANGUAGE, "interval": self.interval(), "rust_functions": registry["functions"],
                    "rust_strategies": registry["strategies"]}
        if name=="get_market_snapshot":
            return self._view({"section":"market",**args})
        if name=="get_paper_strategy" and args["section"]=="decisions":
            meta=self._view(args)
            # The authenticated local Service, not the caller, resolved this version's
            # concrete trace. File I/O stays outside the economic Service event loop.
            try:
                if (meta.get("strategy_id") != args["strategy_id"]
                        or not all(isinstance(meta.get(k), str) and meta[k].strip()
                                   for k in ("strategy_version", "scope", "logical_run"))
                        or "strategy_version" in args and meta["strategy_version"] != args["strategy_version"]):
                    raise ValueError("unbound trace")
                path = paper_trace.service_path(Path(meta.pop("trace_file")), meta["validation_digest"],
                                                meta["install_id"], meta["trace_layout"])
                page = paper_trace.read_page(path, meta["strategy_id"], meta["logical_run"],
                                             offset=args.get("offset"), limit=args.get("limit", 25),
                                             allow_legacy=meta["trace_layout"] == "LEGACY")
            except FileNotFoundError:
                return {**meta,"data":[],"trace_status":"WAITING_FOR_WORKER_TRACE","next_offset":None}
            except (KeyError, TypeError, ValueError, OSError, RuntimeError) as exc:
                raise BridgeError("WORKER_TRACE_UNAVAILABLE", "Cannot verify or read the selected trace") from exc
            return {**meta, **page}
        if name=="get_paper_strategy":
            if "strategy_version" in args:raise BridgeError("INVALID_VERSION_FILTER","Version selection is available for decision traces")
            return self._view({"offset":0,"limit":25,**args})
        if name=="request_paper_activation":
            return self._paper_activation(args, ledger)
        if name=="get_strategy_versions":
            query=self.bridge.control(self.control_path,"strategy-status",strategy=args["strategy_id"])
            reply=query.get("reply") or {}
            if reply.get("status")!="OK":
                raise BridgeError("VERSION_QUERY_FAILED",reply.get("reason","service unavailable"))
            return reply
        if name=="get_component_plan":
            saved = self.state / "interval-plans" / (args["plan_id"]+".json")
            if saved.is_file():
                plan = json.loads(saved.read_text(encoding="utf-8"))
                result = self.interval(plan)
                if result["plan_id"] != args["plan_id"]:
                    raise BridgeError("PLAN_DIGEST", "Interval plan changed")
                return {"interval": plan, **result}
            path=self.state/"plans"/(args["plan_id"]+".json")
            try:
                return {"plan_id":args["plan_id"],"component_plan":json.loads(path.read_text(encoding="utf-8"))}
            except FileNotFoundError as error:
                raise BridgeError("PLAN_NOT_FOUND",args["plan_id"]) from error
        if name=="compose_strategy":
            if "inventory_target" in args:
                args = inventory_composition(args)
            if "interval" in args:
                plan = args["interval"]
                result = self.interval(plan)
                atomic_write_text(self.state/"interval-plans"/(result["plan_id"]+".json"), canonical_json(plan))
                return {"ok": True, **result}
            if ("plan_id" in args)==("component_plan" in args):
                raise BridgeError("INVALID_PLAN_SELECTION","Supply one component_plan or plan_id")
            if "plan_id" in args:
                args={**args, "component_plan":self.call("get_component_plan",{"plan_id":args["plan_id"]},ledger)["component_plan"]}
            if "custom_sources" in args:
                args=dict(args)
                declarations=args.pop("custom_sources")
                if not isinstance(declarations,list) or not 1 <= len(declarations) <= 16:
                    raise BridgeError("INVALID_CUSTOM_SOURCES","Expected 1 to 16 source declarations")
                exe=self.bridge.replay_bin.with_name("myrmeon-reader"+self.bridge.replay_bin.suffix)
                reader=Path(os.environ.get("MYRMEON_MCP_READER_BIN") or exe)
                args["source_bindings"]=[*args["source_bindings"],*[
                    self.bridge.run_json(reader,["--custom-binding"],canonical_json(declaration),
                                         label="custom source binding")["json"] for declaration in declarations]]
            data=self._native("compose",args)
            if data.get("ok"):
                plan=data["request"]["manifest"]["calculation_plan"]
                plan_id=data["request"]["manifest"]["artifact_digest"]
                atomic_write_text(self.state/"plans"/(plan_id+".json"),canonical_json(plan))
                request=data["request"]
                digest=next(value["sha256"] for value in data["validation"]["digests"]["values"]
                            if value["name"]=="manifest")
                ref=sha256_text(canonical_json(request))
                atomic_write_text(self.state/"backtest-versions"/(ref+".json"),
                                  canonical_json({"request":request,"manifest_digest":digest,
                                                  "registered_at_ns":time.time_ns()}))
                data["plan_id"]=plan_id
            return data
        if name in ("read_backtest_diagnostics", "read_backtest_result"):
            task=ledger.get_task(args["task_id"])
            if (not task or task.get("task_id") != args["task_id"]
                    or task.get("principal") != self.principal or task.get("task_type") != "BACKTEST"):
                raise BridgeError("TASK_NOT_FOUND",args["task_id"])
            if name == "read_backtest_diagnostics":
                return {"diagnostics": backtest_diagnostics.view(task)}
            if task.get("state") not in ("SUCCEEDED","ABORTED","REFUSED"):
                raise BridgeError("RESULT_NOT_READY",str(task.get("state")))
            path = Path(task["result_path"]) if task.get("result_path") else None
            cache = self.state / "report-index" / (task["task_id"] + ".json")
            return report_page(path, cache, task, args)
        raise BridgeError("UNKNOWN_TOOL",name)

    def _snapshot(self,item):
        src=self._available_source(item)
        spec=self._download_spec(item)
        if spec is not None:
            return src,spec[1]
        parquet = item["feed"]["format"] == PARQUET_FORMAT
        expected = item.get("sha256")
        folder=self.state/"inputs"
        folder.mkdir(parents=True,exist_ok=True)
        digest=hashlib.sha256()
        name=None
        try:
            if expected:
                sealed = folder / (expected + (".parquet" if parquet else ".data"))
                if sealed.is_file() and sha256_file(sealed) == expected:
                    return sealed, expected
            with src.open("rb") as source, tempfile.NamedTemporaryFile(dir=folder,delete=False) as out:
                name=out.name
                for chunk in iter(lambda:source.read(1<<20),b""):
                    digest.update(chunk)
                    out.write(chunk)
                out.flush()
                os.fsync(out.fileno())
            checksum = digest.hexdigest()
            if expected and checksum != expected:
                raise BridgeError("DATASET_SEAL_MISMATCH", item["id"])
            target=folder/(checksum+(".parquet" if parquet else ".data"))
            # A running Replay may hold the sealed Windows file open while a second
            # submission selects the very same data. Reuse its verified bytes.
            if not target.is_file() or sha256_file(target) != checksum:
                try:
                    os.replace(name, target)
                except PermissionError:
                    if not target.is_file() or sha256_file(target) != checksum:
                        raise
            return target,checksum
        except OSError as error:
            raise BridgeError("DATASET_UNREADABLE",item["id"]) from error
        finally:
            if name:
                Path(name).unlink(missing_ok=True)

    def experiment(self,args,ledger=None):
        request=args.get("request")
        if request is None:
            item=self._backtest_artifacts(ledger).get(args["strategy_ref"])
            if item is None:
                raise BridgeError("UNKNOWN_BACKTEST_STRATEGY",args["strategy_ref"])
            request=item[0]
        validation=self.bridge.validate_manifest(request)
        if not validation.get("ok"):
            raise BridgeError("VALIDATION_FAILED",canonical_json(validation.get("errors",[])))
        manifest=request["manifest"]
        target=self._find("targets",args["target_id"])
        if request.get("execution_scope")!=target["execution_scope"] or "BACKTEST" not in manifest.get("mode_compat",[]):
            raise BridgeError("RESEARCH_TARGET_MISMATCH",args["target_id"])
        if target["execution_scope"].get("product") == "PREDICTION_CLAIM":
            actions = [r["action"] for r in request.get("program", {}).get("rules", [])]
            native = [a for a in actions if a["kind"] in ("PLACE_NATIVE", "PLACE_NATIVE_BOUND")]
            if native:
                if (manifest.get("mode_compat") != ["BACKTEST"]
                        or "PREDICTION_IMMEDIATE_REPLAY" not in manifest.get("authorized_capabilities", [])
                        or any(a.get("native_order", {}).get("order_type") not in ("FAK", "FOK") for a in native)):
                    raise BridgeError("REPLAY_ORDER_UNSUPPORTED", "Compose an explicit prediction_immediate_replay FAK/FOK plan")
                if not target.get("price_tick"):
                    raise BridgeError("REPLAY_TICK_REQUIRED", "Set price_tick on the prediction replay target")
            if any(a["kind"] == "BUY_FAK_BUDGET" or "total_pusd" in a for a in actions) and any(k in target for k in ("qty_step", "max_qty")):
                raise BridgeError("REPLAY_BUDGET_FILTER_UNSUPPORTED", "Budget buys cannot apply qty_step or max_qty")
        bindings=manifest["source_bindings"]
        provided = args.get("datasets", [])
        selections = {item["alias"]: item for item in provided}
        aliases = {binding["alias"] for binding in bindings}
        if len(selections) != len(provided) or not set(selections) <= aliases:
            raise BridgeError("DATASET_BINDINGS_MISMATCH", "Dataset selections must use unique declared aliases")
        registered = self._catalog().get("datasets", [])
        accepted=args.get("quality",{}).get("allowed_issues",[])
        feeds=[]
        identities=[]
        segment_inputs = []
        for binding in bindings:
            alias = binding["alias"]
            selected = selections.get(alias)
            if selected is None:
                matches = [row for row in registered if all(row["binding"].get(key) == binding.get(key)
                                                           for key in SOURCE_IDENTITY)]
                if len(matches) != 1:
                    raise BridgeError("DATASET_SELECTION_REQUIRED", f"Select one registered dataset for alias {alias}")
                item = matches[0]
            else:
                item = self._find("datasets", selected["dataset_id"])
            if any(item["binding"].get(key) != binding.get(key) for key in SOURCE_IDENTITY):
                raise BridgeError("DATASET_SOURCE_MISMATCH", item["id"])
            if item.get("segment_key"):
                segment_inputs.append(item)
            expected = selected.get("sha256") if selected else None
            download = self._download_spec(item)
            if download:
                if expected is not None and expected != download[1]:
                    raise BridgeError("BACKTEST_INPUT_CHANGED", item["id"])
                self._materialize(item)
            archive=self._archive(item,self._available_source(item))
            snap,sha=self._snapshot(item)
            if expected is not None and expected != sha:
                raise BridgeError("BACKTEST_INPUT_CHANGED",item["id"])
            if item.get("archive_quality_file"):
                attestation=json.loads(self._path(item["archive_quality_file"]).read_text(encoding="utf-8-sig"))
                if attestation.get("dataset_sha256")!=sha:
                    raise BridgeError("ARCHIVE_IDENTITY_UNVERIFIED",item["id"])
            feed={**item["feed"],"source":binding["alias"],"path":str(snap)}
            for key in ("expected_interval_ns", "archive_visibility_delay_ns"):
                if key in item:
                    feed[key] = item[key]
            feeds.append(feed)
            identities.append({"dataset_id":item["id"],"alias":binding["alias"],"sha256":sha, **({"archive_quality":archive} if item.get("archive_quality_file") else {}), **({"dataset_quality":item["dataset_quality"]} if "dataset_quality" in item else {})})
        strategy=manifest["strategy_id"]
        config={k:target[k] for k in ("base","quote","fee_bps","domain","balances","max_events")}
        config.update({k:target[k] for k in ("spot_fees","risk","perp","inventory","send_delay_ns","fill_visibility_ns","price_tick","qty_step","min_qty","max_qty","min_notional","market_policy","cut_deadline_ns","prediction_settlement") if k in target})
        if segment_inputs:
            if len(segment_inputs) != len(feeds) or len({item["segment_key"] for item in segment_inputs}) != 1:
                raise BridgeError("SEGMENT_MISMATCH", "Select one verified interval without crossing gaps")
            if segment_inputs[0]["segment_status"] == "SNAPSHOT_ONLY":
                config["independent_prediction_snapshots"] = True
        allocation=dict(target["allocation"])
        if "initial_capital" in args:
            entered=args["initial_capital"]
            if (not isinstance(entered,str) or not re.fullmatch(r"[0-9]{1,18}(?:\.[0-9]{1,8})?",entered)
                    or not 0 < Decimal(entered) <= Decimal(allocation["amount"])
                    or allocation["asset"]!=target["quote"]):
                raise BridgeError("INVALID_BACKTEST_CAPITAL","Choose a positive amount within the target's quote allocation")
            allocation["amount"]=entered
            config["balances"]={**config["balances"],target["quote"]:entered}
        config.update({"mode":"BACKTEST","logical_run":"r"+validation["validation_digest"][:14],"timeline":"mcp-historical",
            "product":target["execution_scope"]["product"],"inventory":target.get("inventory",[]),
            "allocations":[{**allocation,"strategy":strategy}],"runs":1,"include_semantic_trace":True,
            "strategy":{"id":strategy,"version":manifest["strategy_version"],"manifest":manifest,"component_plan":manifest["calculation_plan"],
                        "program":request.get("program",{"schema":"myrmeon-strategy-ir/1","rules":[]}),"decision_triggers":manifest["decision_triggers"],
                        "authorized_capabilities":manifest["authorized_capabilities"]},
            "historical_feeds":feeds, "source_bindings":bindings,"research_input":identities})
        if manifest.get("order_deadline_ns"):
            config["execution_authorization"]={"schema":"myrmeon-strategy-execution-authorization/1",
                "authorization_ref":"isolated-backtest-only","strategy_id":strategy,"strategy_version":manifest["strategy_version"],
                "manifest_digest": next(v["sha256"] for v in validation["digests"]["values"] if v["name"]=="manifest"),
                "auth_generation":1,"max_order_deadline_ns":manifest["order_deadline_ns"]}
        if "window" in args:
            window=args["window"]
            if window.get("warmup_start_ns", window["start_ns"]) > window["start_ns"] or window["start_ns"] > window["end_ns"]:
                raise BridgeError("INVALID_WINDOW","Expected warmup_start_ns <= start_ns <= end_ns")
            config["research_window"]=args["window"]
        for key in ("event_limit","decision_limit","fill_limit","send_delay_ns","fill_visibility_ns","fee_bps","spot_fees","perp","market_policy"):
            if key in args:
                config[key]=args[key]
        if accepted:
            config["data_quality"]={"accept_incomplete":True,"allowed_issues":accepted,"accepted_by":self.principal,"note":args["quality"]["note"]}
        content=canonical_json(config)
        digest=sha256_text(content)
        path=self.state/"experiments"/(digest+".json")
        if not path.is_file() or sha256_file(path) != digest:
            atomic_write_text(path,content)
        return path,validation
