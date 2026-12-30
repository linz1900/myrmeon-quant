# Execution modes, native services and operations

## What a restart establishes

The original Journal supplies order identities and outstanding reservations. The current observer checks the wallet. A separate historical review looks for missing or conflicting fills. A Service can respond before the history review completes. A stopped gateway still needs the existing authorized resume path. Neither an unverified history nor a successful public subscription grants order authority.

For the scope of a refusal see [execution protection](../execution-protection.md). For deterministic PAPER callbacks use [strategy recovery](../custom-strategies.md#recovering-a-user-defined-paper-strategy). A lost connection is not an approved pause.

| Mode | Execution and entry | Authority and visible result |
| --- | --- | --- |
| Backtest/Replay | Native Replay uses recorded point-in-time inputs and virtual scheduling. Call `submit_backtest`, open Research, or run `myrmeon-replay --config FILE --out REPORT`. `--research` takes JSON stdin for `compose`, `history` or `normalize_parquet`. | Isolated simulated financial state. MCP requires `research` and `data`. Task state and `outcome_status` differ. `COMPLETE`, `REFUSED`, `ABORTED` and incomplete data remain visible. [Simulation settings](../research-parameters.md) |
| Paper | Reader → Trading Service and Worker → independent SimVenue → economic Journal. Use `submit_strategy_plan` and `request_paper_activation`. | Requires scoped `deploy`, external approvals, data access, hypothetical capital and active sending gates. `get_paper_strategy` and `get_strategy_versions` need `control`. [Paper lifecycle](../../mcp/LIFECYCLE.md) |
| `LIVE_CONTROLLED` | Native protocol and reconciliation via explicitly local fixture peers using validated bindings and controlled keys. | Tests local delivery and STOP. It cannot authorize an external venue. |
| `LIVE` | Native Binance Spot, USD-M and supported Polymarket adapter paths. Read-only venue verification and reviewed configuration precede operator authorization. | Requires exact venue/account, valid revision/program, risk and execution generation. Review the original account and each strategy authorization. Only an existing approved unallocated pool supports the legacy scoped grant and preflight workflow. Native private `TESTNET` requests are refused. Real-order qualification is external to this release. [Credential workflow](../credentials.md) · [Live account review](../lane-operations.md#set-up-a-capital-managed-live-owner) |

## Research and financial facts

Pass a unique `command_id`, exact `request` or saved `strategy_ref`, registered `target_id`, dataset for every alias and decimal `initial_capital` up to the target allocation. Operators may add presets. `window.start_ns`/`end_ns` are inclusive availability-clock Unix ns. Optional warmup precedes execution. Poll `get_task` and open `read_backtest_result`. When field bytes are paged, follow `next_offset` to completion and verify the SHA. Save input identities, strategy digest, actual effective parameters, execution bounds and quality.

Visible depth drives IOC and supported FAK. The order can cross spread, consume multiple levels, fill partially or leave a remainder. A price offset changes the limit. The simulator does not add an extra constant slippage payment or model passive queue priority or endogenous market impact. `send_delay_ns` and `fill_visibility_ns` default to zero and separately move venue arrival and report visibility. Outstanding and UNKNOWN responsibilities remain unsettled.

Use explicit `fee_bps` and Spot fee denomination. Record realized and unrealized P&L separately, including actual fee assets. Spot best bid is a valuation mark even when the held size exceeds depth. Perp uses visible mark and posted margin. Initial/maintenance defaults are 1000/500 bps with positive initial and 0 ≤ maintenance ≤ initial. Paper persists that policy, fences on confirmed breach and settles previously incurred venue reports. Exposure after a breach is not evidence of executable performance. A funding rate observation alone does not book cash flow. Keep qualified payout and resolution facts separate. Unpriced fee assets or pending fees can make exact P&L unavailable. Distinguish fills, parent orders and closed trades. Document sampling, mark conventions and annualization for externally computed statistics. [Effective settings, fees and valuation](../research-parameters.md)

## Configure and observe a lane

Use the product CLI in [Operate a Myrmeon lane](../lane-operations.md) for new supervised Paper and Live lanes. The Supervisor starts Journal, local SimVenue when applicable, Trading Service, Reader and the prepared native Worker in dependency order. It matches readiness to the launched process and exposes authenticated status through Control. The component configuration below is used for existing operator-managed installations and developer diagnostics.

| Program | Config and effects |
| --- | --- |
| `myrmeon-journal --config FILE` | `bind`, `token`, `boot_file`, `pg`, `state_dir` and `ready_file`. PG subkeys `host`, integer `port`, `user`, `password` and `database`. Role operates `myrmeon_journal`. `max_received` defaults 200000. PostgreSQL commits a contiguous absolute stream prefix. |
| `myrmeon-sim-venue --config FILE` | `bind`, common boot/token/timeline, `venue`, `account`, `instrument`, `product` (default SPOT), base/quote, decimal `base_liquidity`/`quote_liquidity`, integer `fee_bps`, `tape_path`, `ready_file` and optional `spot_fees`. The independent tape reports fills and other native outcomes. |
| `myrmeon-trading-service --config FILE` | Mode, loopback bind, separate IPC/control tokens, boot, `logical_run`, timeline, `client_namespace`, `domain` (IDs, venue, account, product, instrument), base/quote, balances, allocations, optional inventory, `limits`, `capital`, risk contract version, integer fee and order deadline (ns), peer `venue`/`journal`, ready/status/STOP paths, optional `perp`, `market_sources`, `strategy_management` and `recovery`. Amounts are decimal in the bound asset and price bands use bps. Rate capacity/refill default 50 (tokens and tokens/s). `allow_auto_recovery` defaults false and `max_position_notional` defaults zero. |
| `myrmeon-reader --config FILE` | Imports and publishes exact bound market events. Uses approved scope, peer identity and externally configured Raw directory. [Market data](Market-data.md) |
| `myrmeon-strategy-worker --config FILE` | Service-managed Paper launches with its own one-use credential. Manual configuration requires exact service, run, input, version and authorized capability bindings with external state/report/log paths. Worker emits decisions and proposals. Native Service admits, executes and settles them. |
| `myrmeon-control` | Use `--config FILE --action status`. Control config binds `control_addr`, boot, IPC/control tokens, mode, `scope` as `<venue>-<instrument>` and optional principal. An authorized `--action stop --strategy STRATEGY --command-id ID` without a request is an emergency stop for the current holder of that tag. A replacement can receive it. For a reviewed capital contract use the [bound desktop operation](../lane-operations.md#scoped-stop-and-order-recovery-in-25-development). [All commands](../command-reference.md) |
| `myrmeon-supervisor` | Optional supervisor takes named `components`, a `scenario` and report path. Each component has `program`, `config`, `log` and `autostart` (default true). `shutdown` defaults true at end of scenario. The scenario runner can affect children and inject faults. Use it only for the reviewed scenario. |

Paper templates leave capital/approvals blank or zero. Supply hypothetical account balances, strategy allocation and correct scopes explicitly. The file-based recovery configuration can include `recovery.pg`, `recovery.venue_tape`, account witness and approval. Keep the original identity and authoritative records. A Worker checkpoint alone cannot determine a venue result. [Install](../../INSTALL.md) · [Paper lifecycle](../../mcp/LIFECYCLE.md)

## STOP, restore and financial responsibility

Inspect the STOP receipt for `memory_gate_closed`, `durable_ack` and `strategy_stopped`/`gateway_stopped`, plus persisted scope and Journal. Save the original command ID and exact install ID. Continue reconciliation for an uncertain acknowledgment, unsettled order, late fill or disk failure. STOP fences new order sending and leaves balances, exposure and obligations in their existing economic state.

The Journal's published/received/durable positions are tied to the continuous stream across epochs. Check account/venue facts, reserved cash, still-open positions, receipt and sequence before restart. `request_recovery` requires a separate authority and does not reopen the sending gate. Recovered Paper activation binds the exact version and generation. Preserve stop fences and retain old versions' responsibility. Closing the UI or MCP leaves separately launched native processes active.

### 2.5 development diagnostics

- Compare the effective STOP command, reason, writer instance, epoch, boot, account, risk domain, authorization generation and economic stop sequence. Local `durable_ack` covers the revocation file. `journal_stop_durable` separately confirms the economic record. A healthy connection alone proves neither.
- The top-level `durable_prefix` and `restore_durable_prefix` describe the restore point. For current progress use `live_durable_prefix` or `journal.durable_prefix`. Compare it with the produced and received positions, `append_through`, retained copies and `caught_up`. A later connection cannot clear an explicit Journal integrity fault for the current writer. Preserve the original history and resolve the divergence through verified recovery.
- For a manual ticket compare `journal_sequence` with `required_journal_sequence` and check `journal_barrier` and `withdrawable`. The original deadline and both durability checks still apply. An installed ticket can be exposed even when its reply is missing. Do not submit it again.
- A shutdown request starts a distinct operation. Observe writer and report completion, obligations and the final durable boundary. An unconfirmed drain requires recovery. The new reservation and close markers remain restricted to controlled fixtures. [Validation scope](../../VALIDATION-2.5.0.md).

## Data, logs and maintenance

| Data owner | Storage and lifecycle |
| --- | --- |
| Journal | PostgreSQL `myrmeon_journal` tables and private disk state. Use approved backup/restore and preserve stream, epoch and sequence. |
| Reader and normalized history | Checksummed per-session Raw `.jsonl.zst` files plus separate sealed normalized JSONL/Parquet and attestations. [Archive conversion](Market-data.md#raw-retention-and-closed-archive-conversion) |
| Worker and Service | Preserve model/checkpoint, pending labels, version registry, revokes, recovery receipts, status, decision events and readiness. Restore them with matching economic state. |
| MCP | External task and command receipts, input cache, result artifacts and append-only audit JSONL. `MYRMEON_MCP_LEDGER_MAX_ACTIVE` defaults 2048, clamps 16–65536, and bounds active receipts while preserving effects. `MYRMEON_MCP_TIMEOUT_MS` defaults 120000 and clamps 1000–600000. |
| Native logs | Configured private paths and process stdout/stderr. Trace settings `MYRMEON_TRACE_DIR` and `MYRMEON_TRACE_RUN_ID` apply on supported paths. Ordinary logs have no automatic compression/retention. Rotate closed files through operator-controlled maintenance. [Fault diagnostics](../fault-observations.md) |
| Credentials | User-specific Windows DPAPI and ACLs protect the local credential store. Use redacted status. Workbench access is a separate setting. [Credentials](../credentials.md) |

For disk inventory, configure disjoint absolute `raw` and `normalized` roots in `storage.json` and set `MYRMEON_STORAGE_CONFIG`. `get_storage_usage` requires `data` and reports bytes, count, free space and net growth since the preceding sample. First growth is null. PostgreSQL has separate maintenance.

Retention starts disabled. `set_storage_retention {"kind":"raw","days":30}` needs `data` and the `retention_principals` allowlist. Positive integer days use file modification time. Null/omitted disables expiry. Overrides live beside the configuration in SQLite. Approve retirement, verify the catalog has no reference and move only closed files into the matching `retired` directory. Use `& $myrPython "$myrProgram/mcp/myrmeon_storage.py" --config "$myrConfig/storage.json"` for preview. `--apply` deletes eligible regular `.zst` or `.parquet` files therein. `--interval-seconds` is a positive operator-scheduled interval. Logs, active archives, credentials and financial tables are outside this cleanup.

Processor placement defaults to OS scheduling. Use `--cpu-topology`, `--cpu-plan FILE` and the Supervisor/UI controls when allocating physical CPU cores. Check PID and actual masks. The user package uses Candle CPU. [Optional CPU affinity](../cpu-affinity.md) · [Requirements](../../REQUIREMENTS.md)
