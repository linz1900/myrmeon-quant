# Myrmeon command reference

## Select a read path

For public market discovery use the research projection described in [the MCP guide](../mcp/README.md#selecting-a-public-market). For a retained export follow [dataset registration](../mcp/README.md#register-a-local-research-dataset). Reading coverage starts neither a subscription nor a trading process. The native market catalog identifies wire capabilities. A running subscription, an archived interval and account permissions each need their own evidence.

For an unresolved order use the original request ID. A Service status read reports the current process. A resume or shutdown is a separate operation. See [lane operations](lane-operations.md).

## Private development · Ownership and history

Use matching local PAPER Service and Journal builds. Preserve the original status directory, Journal and simulator histories together. A namespace conflict or unavailable writer session requires the original assignment and compatible peers. Do not rename an account, remove a marker or retry with an empty database. After a PAPER resume, wait for the verified Worker and its first accepted input before reviewing another pause. Request fresh consent on each subsequent resume. The original deadline remains in force.

For verified research statements, `read_research_experiment` accepts `portfolio` with the zero-based `evidence` index from the registered experiment. Select one evidence view per request. See [portfolio instructions](portfolio-returns.md).

For `repair-closed-archive`, the version 2 observation permits an executable change on two independently retained, stopped controlled copies. Supply the complete new inventory with the second observation. The original event prefix, historical rules and outside histories are still required. The result is a private copy with no send authority.

## Selection during operator review

If the installed program changes while a confirmation is open, reopen the selected program and review the current request. Cancellation and read-only inspection remain available. The existing confirmation is sufficient while the same installation stays selected.

## 29 December 2026 UTC · Reviewed private development paths

### Review a single PAPER installation

In Trading Records, select the current local PAPER Spot installation and review pause or resume. A pause closes admission while prior orders may still fill. Wait for `PAUSED`. A resume requires the original sealed state, independent account evidence, the prescribed stopped restarts and an unexpired grant. Select the current run again after a verified resume. A stale run identity from before the resume cannot start another cycle. For shared Spot purchases, retain all evidence required by the [settlement rules](lane-operations.md#reconciling-a-later-paper-purchase).

The control client takes `--config FILE --action strategy-review --strategy ID --command-id CMD --request FILE` and an optional `--approval REF`. The JSON request names `operation` (`pause-strategy` or `resume-paused-strategy`) and the installation's five-field `run` with `strategy_version`, `install_id`, `manifest_digest`, `order_timeline` and `execution_scope`. For a shared resume include a distinct `gateway_approval_ref`. The review returns a request digest. It consumes neither the command nor an approval. `READY` covers review only. Submission rechecks eligibility, authorization, input history and the Worker.

For a resume use the displayed operator command with the same command ID and reviewed digest. Its form is `Myrmeon.py approve-paper --lane DIR --resume-paused-strategy --strategy ID --command-id CMD --digest SHA256`. For shared operation include `--gateway-approval-ref REF` and confirm both roles. The original expiration remains in force. Issuing approval does not start a Worker. Enter the references, review again and explicitly confirm the operation. Check `strategy-status` after `PAUSE_PENDING` or `RESUME_LAUNCHED`. A missing response warrants checking the original command and installation before further action.

### Local sessions and archives

- `service.recovery.paper_client_range` is a boolean for an isolated loopback Spot simulator with `ordinary_paper_restart` enabled and closed local account evidence. It defaults off. A confirmed range belongs to one writer. A missing bound, unsupported history or exhausted range blocks new client IDs. Keep the same configuration and evidence on restart. The separate account-witness resume flow uses the original configuration.
- `myrmeon-control repair-closed-archive ORIGINAL_PIN ORIGINAL_OBJECTS OBSERVATION_PIN OBSERVATION_ROOT` reads the original sealed copy on standard input and emits a separate rebuilt copy for a proven later prefix. Keep both observations. Recheck the output with `verify-closed-copy SHA256`. No active state is replaced and the copy grants no send authority.
- The local Reader and Service interfaces are documented in the local cash guide. Their input digests identify exact documents. They provide no external execution authority.

## Adverse prices in local Replay

In a direct `--simulate-local-depth` request for `local-covered-session/1`, `local-covered-program/1` or `local-covered-program/2`, the `model` value may be `{"schema":"levels-ioc/2","slippage_ticks":1}`. This adds one listing tick to an executable buy and subtracts one from a sale. Costs and fees use the shifted price. The order limit still applies. The original level supplies the volume. Use synthetic BACKTEST or PAPER data only.

Use a fresh request digest for a different tick count. `--resume-local-depth` requires a prior result from the same request. Use the existing `levels-ioc/1` string for historical reports or registered dataset profiles. The complete input framing is in `LOCAL-CASH.md` in the development checkout.

## 29 December 2026 · Reserved funds on an interrupted PAPER lane

On an incomplete stopped PAPER replacement, `strategy-status` with `--strategy` may return [`book_recovery`](../../plans/2.5.0/evidence/engine/paper-book-recovery.md) next to `strategies`. It describes the current ledger book, independent of installation history. Compare `economic_sequence` with `journal_durable` before using the amounts. A missing field alone proves neither settlement nor send authority. The filtered `get_strategy_versions` read passes this status through.

## Returning revoked Spot inventory

The funding page maps `exit_position` to this same private command. The preview only accepts the allocation, instrument, base asset, quantity and financial revision. The bridge fixes the original operator and the destination. See [funding checks](../../plans/2.5.0/evidence/engine/inventory-exit.md#funding-page-follow-up).

The private controlled build accepts `myrmeon-control.exe capital exit-position`. It reads one reviewed member document on standard input through the local operator interface used by `capital exit-principal`. It is restricted to an explicitly revoked `LIVE_CONTROLLED` Spot grant.

Keep the original service, control, principal and account binding, including the outer quote `asset`. In `request`, set `action` to `EXIT_POSITION` and supply `command_id`, `grant_id`, `grant_generation`, `allocation_id`, `instrument`, the base `asset`, a positive `quantity`, current `financial_revision` and `expires_at_ms` no more than 60 seconds ahead. The destination is fixed. Reuse the exact request when checking an uncertain reply. [Controlled example and limits](../../plans/2.5.0/evidence/engine/inventory-exit.md).

The native Worker provides `--interval-series SPEC DIRECTORY SECONDS` and `--interval-series-plan LANE`. See [interval series](interval-series.md).

The source candidate adds `myrmeon-paper-exit CONFIG.json DIRECTORY` for
[coordinated simulated exits](exit-schedule.md). Use one persistent
directory per simulation and send newline-delimited JSON frames on stdin.
The process has no exchange connection or private account controls.

**Current AI access:** the ordinary MCP `tools/list` exposes only the four-capability surface plus base helpers. Desktop → Settings → AI 权限 writes `research` (market/data, composition, validation, Backtests, research), `paper` (PAPER-only strategy management; auto-enables research) and independent `live_proposal` (only `propose_contract`) and `live_read` (selected local observations) grants. See [current tools](../mcp/README.md#tools-added-for-251). Legacy `deploy`, `control`, `execute_once`, `capital_*` and `risk_select` tools described below remain operator/internal references and are hidden from and rejected for ordinary AI clients. `submit_strategy_plan` and `request_paper_activation` need no user-supplied `approval_ref` when the `paper` capability is on; the native validation, limits, STOP, idempotency and confirmation checks are unchanged. See [MCP setup](../mcp/README.md#ai-access-model-current) and [Paper lifecycle](../mcp/LIFECYCLE.md#current-ai-paper-flow).

This index covers the local MCP tools and nine Windows native executables. In a connected agent session you can ask in ordinary language. The agent discovers the schema with `tools/list`, selects a tool and supplies structured arguments. A shell command runs a local executable.

**Example** · “Which BTC datasets can I use?” → `list_datasets` → select the venue, product and channel → `get_dataset_quality` with the returned dataset ID. For a worked research and Paper workflow see the [agent guide](../AGENTS.md).

In the tables, required and optional are top-level argument names from the advertised schema. Use the live schema for types, allowed values and nested objects. Scope names describe the authenticated principal. Some operations also require an external approval, a connected service or an allowlisted operator.

## Connection, control and storage · 连接、控制与存储

| MCP tool | Purpose | Required | Optional | Scope | Effect |
| --- | --- | --- | --- | --- | --- |
| `get_session_context` | Activate Parent and check minimal current state · 进入交互模式 | — | `known_context`, `text_only` | Active grant, scoped projection | Read |
| `open_workbench` | Open the local desktop at a fixed page and focus its window · 打开工作台并定位页面 | — | `page`, `focus` | Active grant | Local UI only |
| `update_research_objective` | Maintain an explicit research pointer · 更新活动目标 | `action`, `objective_id`, `expected_revision` | `title` on activation, `task_ids` | research | Research metadata |
| `get_local_activity` | Identify the principal and find its recent commands · 查权限与回执 | — | `command_id` | Authenticated principal with an unexpired grant | Read |
| `status` | Read connected Service status and the task summary · 查系统状态 | — | — | `control` | Read |
| `system_status` | Compatibility alias for status · 同一状态的兼容名称 | — | — | `control` | Read |
| `get_storage_usage` | Check storage, free space, growth and policy · 查占用和增长 | — | — | `data` | Sample |
| `set_storage_retention` | Change expiry policy for retired archives · 修改归档清理政策 | `kind` | `days` | `data` | Change policy |
| `request_stop` | Stop one strategy, or the lane if strategy is omitted · 停指定策略或整个通道 | — | `strategy`, `reason`, `command_id` | `control` | STOP |
| `request_recovery` | Request approved economic recovery · 按已有审批申请恢复 | `command_id` | `approval_ref`, `reason` | `control` | Request recovery |

<a id="capital-managed-live--live-本金管理"></a>

## Existing pool commands · 旧资金池命令

Ordinary MCP exposes `propose_contract` under `live_proposal` for desktop review. The capital tools below describe an internal compatibility interface. For Live, the local grant and task commands apply only to an existing approved `UNALLOCATED` source. They cannot draw from a personal book or a fixed strategy.

Every managed request binds `grant_id` and `grant_generation` on the configured lane. Mutations also use a stable `command_id`. The local operator issues or revokes the upper grant through `Myrmeon.py capital grant` or `capital revoke`, and issues a private task capability with `capital delegate`. [Setup and exact input examples](lane-operations.md#set-up-a-capital-managed-live-owner)

| MCP tool | Purpose | Additional fields | Scope |
| --- | --- | --- | --- |
| `capital_status` | Read scoped native grant, allocations and live contract status · 查本用途授权与资金分配 | Optional `execution_id` | `capital_use` or `capital_manage` |
| `capital_allocate` | Create a permanent principal allocation · 分配本金 | `allocation_id`, `task_id`, `strategy_id`, `amount`, `allow_additional_principal` | `capital_manage` |
| `capital_split` | Create separate strategy allocations from eligible capital · 拆分本金 | `source_allocation_id`, `allocations` | `capital_manage` |
| `capital_top_up` | Increase eligible allocation principal · 追加本金 | `allocation_id`, `amount` | `capital_manage` |
| `capital_preflight_contract` | Check and bind an exact candidate with an existing allocation · 合同预审 | `allocation_id`, `contract_id`, `generation`, `expires_at_ms`, `kind`, `strategy_request`, `execution_id` for single execution | `capital_use` |
| `capital_activate_contract` | Simulation only · 仅模拟 · Activate the exact continuous contract returned by preflight · 启用持续合同 | `contract` | `capital_use` |
| `submit_single_contract` | Simulation only · 仅模拟 · Submit the exact single contract returned by preflight · 提交一次合同 | `contract`. Standalone prepared contracts use `execution_id`, `manifest_digest` and `program_digest` in their original form. | `capital_use` for managed, `execute_once` for standalone |

## Market and historical data · 行情与历史数据

| MCP tool | Purpose | Required | Optional | Scope | Effect |
| --- | --- | --- | --- | --- | --- |
| `list_market_sources` | Discover supported sources, channels and fields · 查行情能力 | — | — | `data` | Read |
| `get_market_snapshot` | Inspect the managed Paper lane's current Reader facts and book · 查当前行情 | — | `alias`, `instrument`, `venue`, `product` | `data` | Read |
| `list_market_captures` | Find existing Reader captures · 查已有采集 | — | `instrument`, `venue`, `limit` | `data` | Read |
| `read_market_capture` | Read a verified finalized Raw capture preview · 读已封存采集预览 | `key` | `channel`, `start_ns`, `end_ns`, `limit` | `data` | Read |
| `read_recent_market` | Read a bounded active capture window by local availability · 读活跃采集窗口 | `key` | `channel`, `lookback_ns`, `start_ns`, `end_ns`, `after_raw_seq`, `max_bytes`, `limit` | `data` | Read |
| `list_datasets` | Find recorded data and simulated execution targets · 找数据和回测标的 | — | — | `data` | Read |
| `get_dataset_quality` | Inspect provenance, coverage, depth and gaps · 查数据质量 | `dataset_id` | — | `data` | Inspect data |
| `read_market_history` | Read observations within the selected available-time interval · 读历史记录 | `dataset_id` | `expected_sha256`, `start_ns`, `end_ns`, `offset`, `limit` | `data` | Read |
| `prepare_backtest_data` | Prepare selected operator-registered archives in the local cache · 下载或复用已登记数据 | `dataset_ids` | — | `data` | Prepare cache |
| `discover_polymarket_markets` | Discover public markets and outcomes · 找预测市场与结果资产 | — | `cursor`, `limit`, `closed` | `data` | Public query |
| `read_polymarket_book` | Read a public order book for a market and outcome · 查指定结果的盘口 | `market_id`, `outcome` | — | `data` | Public query |
| `read_polymarket_trades` | Page through public trades for a condition · 查指定条件的成交 | `condition_id` | `cursor`, `limit` | `data` | Public query |

## Strategy design and learning · 策略设计与计算

| MCP tool | Purpose | Required | Optional | Scope | Effect |
| --- | --- | --- | --- | --- | --- |
| `list_components` | Discover compiled indicators and learning components · 找指标和学习组件 | — | — | `research` | Read |
| `get_strategy_language` | Discover operands, actions and example programs · 查表达式和动作 | — | — | `research` | Read |
| `compose_strategy` | Build and validate a strategy artifact · 组合策略并保存计划 | `strategy_id`, `strategy_version`, `execution_scope`, `source_bindings`, `program`, `decision_triggers` | `component_plan`, `plan_id`, `order_deadline_ns`, `resource_limits` | `research`, `data` | Compose |
| `get_component_plan` | Reopen a saved component plan · 读取计算计划 | `plan_id` | — | `research` | Read |
| `validate_strategy_manifest` | Validate an exact strategy request and obtain its digest · 验证版本和摘要 | `request` | — | `research`, `data` | Validate |

## Backtests and results · 回测与结果

| MCP tool | Purpose | Required | Optional | Scope | Effect |
| --- | --- | --- | --- | --- | --- |
| `list_backtest_versions` | Find strategy versions eligible for replay · 查可回测的版本 | — | `strategy_id`, `strategy_version`, `manifest_digest` | `research`, `data` | Read |
| `submit_backtest` | Queue native Replay with the independent local Supervisor and return a durable task ID · 提交后台回测 | `command_id` | `preset_id`, `reason`, `strategy_ref`, `initial_capital`, `request`, `datasets`, `target_id`, `window`, `quality`, `event_limit`, `decision_limit`, `fill_limit`, `fee_bps`, `spot_fees`, `perp`, `send_delay_ns`, `fill_visibility_ns`, `market_policy` | `research`, `data` | Queue job |
| `cancel_backtest` | Request cancellation of a backtest owned by the current principal · 取消回测 | `task_id`, `command_id` | `reason` | `research`, `data` | Request cancellation |
| `get_task` | Read your task state and outcome · 查进度与结果状态 | `task_id` | — | Task owner¹ | Read |
| `list_backtest_runs` | Find your previous runs and task IDs · 找历史实验 | — | `before`, `strategy_id`, `strategy_version`, `manifest_digest`, `limit` | `research`, `data` | Read |
| `read_backtest_diagnostics` | Inspect observed Backtest stages and fixed error codes | `task_id` | — | `research`, `data` | Read |
| `read_backtest_result` | Read a saved report, field or page · 读取报告与明细 | `task_id` | `field`, `offset`, `limit` | `research`, `data` | Read |

## Paper operations · Paper 策略运行

| MCP tool | Purpose | Required | Optional | Scope | Effect |
| --- | --- | --- | --- | --- | --- |
| `submit_strategy_plan` | Prepare or install an approved Paper version · 准备或安装策略版本 | `command_id`, `request` | `approval_ref`, `prepare_only`, `reason` | `deploy` | Deploy / prepare |
| `request_paper_activation` | Activate an installed version under its approval · 激活策略 | `task_id`, `command_id`, `approval_ref` | — | `deploy` | Activate |
| `get_strategy_versions` | Inspect installed and superseded versions · 查安装与运行状态 | `strategy_id` | — | `control` | Read |
| `get_paper_strategy` | Read assets (section `assets`), strategy, orders, fills or decision details · 查资产和交易明细 | `strategy_id`, `section` | `strategy_version`, `offset`, `limit` | `control` | Read |

¹ For your own task, `get_task` accepts control scope, or the scopes for that task type (research and data for Backtest, deploy for installation).

- For `submit_backtest`, select a supported request shape: an operator preset or a strategy version/request with the matching target and data selections. A command ID alone cannot start a useful run.
- For `compose_strategy`, supply a component plan or refer to a saved plan. For `submit_strategy_plan` and activation, follow the [approval and readiness procedure](../mcp/LIFECYCLE.md).
- `set_storage_retention` additionally checks the storage administrator allowlist. Omitting `days` disables expiry for that class. A policy change affects subsequent cleanup.
- Use `request_stop` with the strategy ID when the intention is to stop only that strategy. Economic recovery and permission to send are separate operations.

## Native Windows commands · 本机命令

Use the executable in the installation’s `bin/` directory or its full path in a portable build. Each executable supports `--help`. Here `FILE` denotes a local configuration or request file. Services need their corresponding configuration.

| Executable | Common entry points | Purpose |
| --- | --- | --- |
| `myrmeon-control` | `credentials setup`, `credentials status`, `capital grant`, `capital revoke`, `capital delegate`, `--config FILE --action status` | Open the private local credential window, manage legacy pool grants and task capabilities, or inspect redacted account and Service status. |
| `myrmeon-reader` | `--market-catalog`, `--config FILE`, `--polymarket-claims`, `--polymarket-receipt`, `--polymarket-resolution`, `--polymarket-redemption-receipt` | Discover market capabilities, run a Reader or inspect Polymarket claims, receipts, finalized payout weights and redemption transactions. |
| `myrmeon-replay` | `--config FILE --out REPORT`, `--research` | Run a native Backtest or handle a structured research request. |
| `myrmeon-strategy-worker` | `--config FILE` | Run the configured strategy calculation and inference process. |
| `myrmeon-trading-service` | `--config FILE` | Start the configured Economic Core and Gateway. |
| `myrmeon-journal` | `--config FILE` | Run economic Journal persistence. |
| `myrmeon-sim-venue` | `--config FILE` | Run the independent simulated venue for configured Paper execution. |
| `myrmeon-supervisor` | `--config FILE`, `--cpu-topology`, `--cpu-plan FILE`, `--cpu-bridge FILE PYTHON BRIDGE` | Supervise configured local processes or inspect/apply their CPU configuration. |

Other operator commands on `myrmeon-control` include `credentials apply`, `credentials verify`, `credentials inspect-live`, `credentials authorize-live` and `inspect-live-worker FILE`. Credential entry, authenticated read verification and enabling real sending are three distinct operations. For request fields, see [local operator instructions](credentials.md).

Service control actions accepted with `--config FILE --action ACTION` are `status`, `stop`, `recover`, `start-recovered-paper`, `install-strategy`, `activate-strategy`, `strategy-status` and `strategy-view`. Use the configured operator identity and the corresponding request/approval; starting a service and issuing an order are different operations.

## Requests to use as examples

Replace uppercase sample IDs with identities returned by the installed lane or granted by the operator. A `REQUEST` placeholder denotes the complete JSON object returned by composition, supplied directly as an object. Query [the capabilities manual](../CAPABILITIES.md) for effects, failure conditions and mode-specific setup.

- Use `get_session_context {}` for entry. Deeper, task-specific diagnostics can use `get_local_activity {}`, `status {}` or `system_status {}`, `get_storage_usage {}`, `list_market_sources {}`, `list_datasets {}`, `list_components {}` and `get_strategy_language {}`. `get_local_activity {"command_id":"COMMAND"}` can reopen a recorded receipt. For research methods, use `read_research_method {}` and then the returned catalogue entry's `method` and `revision` with the research grant.
- To show the user a local view, use `open_workbench {"page":"proposals","focus":true}` after delivering a contract draft. The page is one of `home`, `strategies`, `backtest`, `paper`, `live`, `proposals`, `orders` or `settings`; `focus` defaults to true. It reuses the running window and starts the executable named by the active installation pointer when no window exists. It only requests desktop navigation: it does not write a contract, place an order, approve anything or start a strategy.
- History and availability use `get_market_snapshot {"alias":"spot-book"}`, `get_dataset_quality {"dataset_id":"DATASET"}`, `read_market_history {"dataset_id":"DATASET","offset":0,"limit":100}` and `prepare_backtest_data {"dataset_ids":["DATASET"]}`. Use `discover_polymarket_markets {"limit":20,"closed":false}`, `read_polymarket_book {"market_id":"MARKET","outcome":"Yes"}` and `read_polymarket_trades {"condition_id":"CONDITION","limit":20}` for public prediction data.
- Strategy work uses `compose_strategy` with the bound scope, full sources and the discovered example program, `get_component_plan {"plan_id":"PLAN"}` and `validate_strategy_manifest {"request":REQUEST}`. List compatible reusable outputs with `list_backtest_versions {"strategy_id":"STRATEGY"}`. Submit with `submit_backtest {"command_id":"EXPERIMENT","request":REQUEST,"target_id":"TARGET","datasets":[{"alias":"spot-book","dataset_id":"DATASET"}],"initial_capital":"100"}`.
- Task and results use `get_task {"task_id":"TASK"}`, `list_backtest_runs {"limit":20}` and `read_backtest_result {"task_id":"TASK","field":"ledger","offset":0,"limit":4096}`. Read the return envelope and repeat its next offset where present.
- Paper uses `get_strategy_versions {"strategy_id":"STRATEGY"}` and `get_paper_strategy {"strategy_id":"STRATEGY","section":"orders","limit":20}`. Approved deploy uses `submit_strategy_plan {"command_id":"INSTALL","request":REQUEST,"approval_ref":"APPROVAL","prepare_only":true}` then `request_paper_activation {"task_id":"TASK","command_id":"ACTIVATE","approval_ref":"APPROVAL"}`.
- Only for approved operating actions, `request_stop {"strategy":"STRATEGY","reason":"operator request"}`, `request_recovery {"command_id":"RECOVERY"}` and `set_storage_retention {"kind":"raw","days":30}` use separate scope and authorization rules.

All eight programs support `--help` and `--version`. `myrmeon-replay --research` and the Polymarket Reader operators consume structured input from stdin. Commands taking `--config` should point at the operator's external file. Validate a management reply's schema, scope and status as well as the process exit code. [Install](../INSTALL.md) · [Troubleshooting](../TROUBLESHOOTING.md)
