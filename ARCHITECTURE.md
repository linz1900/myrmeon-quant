# Myrmeon architecture

**English** · [简体中文](ARCHITECTURE_CN.md)

To trace an order, distinguish three kinds of evidence. An MCP receipt records how the system handled a management command. The Journal records durable economic events for a risk domain. Venue reports provide evidence of order status and fills. A successful management command alone does not establish that an order filled.

## Runtime overview

Arrows show the main calls and data flows. The diagram expands the Trading Service process and omits most acknowledgments, monitoring, and process supervision. Each mode uses a subset of these paths.

```mermaid
flowchart TB
    A["AI client"] -->|stdio| M["Python MCP server"]
    M --> L["Command ledger"]
    M --> R["myrmeon-replay research entry point"]
    M --> C["myrmeon-control"]
    U["Desktop workbench"] --> T["Tauri and Python bridge"]
    T -->|Status and reviewed operations| C
    C -->|Control commands| S
    D["Market Reader"] -->|Market snapshots| W["Strategy Worker"]
    W -->|Proposals| S
    subgraph TS["Trading Service process"]
        S["Risk domain owner and EconomicCore"] -->|One-time send claim| G["Gateway"]
        G -->|Transport facts| S
        G --> V["Venue adapter"]
    end
    V --> X["Simulated or external venue"]
    X -->|Venue reports| S
    S -->|Economic events over IPC| J["Independent Journal"]
    J --> P[("PostgreSQL")]
    P -->|Read on restart| H["Recovery and reconciliation"]
    H -->|Restored state| S
```

The [Supervisor](native/myrmeon-runtime/src/supervisor.rs) starts and stops components and coordinates control commands. It cannot grant trading authority. The [MCP entry point](src/myrmeon/runtime/mcp_server.py) loads the [Python server](mcp/myrmeon_mcp_server.py). Its stdio session has a separate lifecycle from the Trading Service. Disconnecting the client does not establish that trading has stopped.

## Three paths through the system

1. **Research and backtesting.** [Product tools](mcp/myrmeon_mcp_product.py) can invoke native research operations through `myrmeon-replay --research`. The [in-process backtest driver](native/myrmeon-runtime/src/backtest.rs) advances a virtual clock to feed historical data, run strategies, and simulate matching. It reuses the economic core without requiring network services or PostgreSQL.
2. **Management and operations.** MCP uses [policy checks](mcp/myrmeon_mcp_policy.py), a [durable command ledger](mcp/myrmeon_mcp_ledger.py), and a [Rust bridge](mcp/myrmeon_mcp_rustbridge.py) to handle controlled requests. On the desktop, [Tauri](desktop/src-tauri/src/lib.rs) calls the [workbench bridge](desktop/bridge/workbench_bridge.py). For operations such as status queries, [operator_live](desktop/bridge/operator_live.py) invokes the same native control client. Check both entry points when changing a shared command.
3. **Market data and execution.** The [Reader](native/myrmeon-runtime/src/reader.rs) publishes snapshots from pinned book versions and archives raw data separately. In component-plan mode, the [Worker](native/myrmeon-runtime/src/worker.rs) updates declared components first. Only events on a declared decision channel can trigger a proposal. The [Service](native/myrmeon-runtime/src/service.rs) owns the risk domain's economic state and decides whether to authorize a send. The [Gateway](native/myrmeon-runtime/src/gateway.rs) rechecks authorization at the write boundary, uses the [adapter](native/myrmeon-runtime/src/adapter.rs) to reach the venue, and returns transport facts to the Service. MCP stays out of the per-order path.

### Desktop funds and risk

The [funding bridge](desktop/bridge/funding_bridge.py) resolves the selected account and the existing service. A verified private Binance spot Live account can authorize and move principal between its own books. This grants no trading, contract, profit management, risk management or delegation rights. Other personal Live accounts retain the read-only health view. Controlled Binance spot loopback and Paper each have their own permitted actions. The desktop keeps the exact reviewed plan, records the attempt before dispatch and reconciles an uncertain result by the original command ID. Only the Service can post economic changes. [ADR 0007](docs/adr/0007-desktop-funding-reviews.md) describes permissions, side effects and receipt handling.

## Module responsibilities and dependencies

The table lists direct crate dependencies within the [Cargo workspace](native/Cargo.toml). The runtime diagram above shows how processes communicate.

| Crate | Responsibilities | Direct workspace dependencies |
| --- | --- | --- |
| [myrmeon-core](native/myrmeon-core/Cargo.toml) | [Economic state transitions](native/myrmeon-core/src/core.rs), risk, strategies, and simulated matching | None |
| [myrmeon-market-state](native/myrmeon-market-state/Cargo.toml) | [Market state and order book structures](native/myrmeon-market-state/src/lib.rs) | None |
| [myrmeon-platform](native/myrmeon-platform/Cargo.toml) | Clocks, processes, IPC, persistence, and PostgreSQL access | core |
| [myrmeon-runtime](native/myrmeon-runtime/Cargo.toml) | [Executable entry points](native/myrmeon-runtime/src/bin), orchestration, backtesting, venue integration, and recovery | core, platform, market-state |

For economic rule changes, start with events and state transitions in core, then check both backtesting and replay. Implement venue protocols in runtime adapters to keep network and database access outside the economic core.

## Invariants and failure recovery

- **Command deduplication.** For writes covered by DurableLedger, the server records intent before performing a side effect and saves the receipt afterward. A retry of the same command reuses the recorded receipt. If the ledger reports `UNCERTAIN_EFFECT`, it refuses to dispatch again. Reconcile the original command with external records.
- **One owner per risk domain.** The Service owns one EconomicCore per domain. The Gateway reports transport facts and the [Journal](native/myrmeon-runtime/src/journal.rs) persists events. Neither makes independent capital decisions. STOP applies within its scope. Other strategies may remain active, and STOP cannot undo requests already sent.
- **Continuous sequencing across epochs.** A `stream_id` keeps its economic sequence across runtime generations (`epoch`). If D is the last durable sequence number, the next event starts at D + 1. Gaps, digest mismatches, or sequence regressions block recovery.

### Trading Service restart

1. Keep sending disabled. Construct the core from the original static configuration or a compatible persisted baseline. The [recovery module](native/myrmeon-runtime/src/recovery.rs) verifies the durable Journal prefix without modifying it, then replays outstanding events in absolute sequence order.
2. Reconcile against independent venue evidence. For the simulated venue, unattributed trades, unresolved fills, and open local orders without matching venue evidence block completion. The Journal must confirm that reconciliation corrections are durable.
3. Check economic restore completion, persistent STOP state, and trusted recovery approval separately. Replay alone cannot authorize sending. The Worker restores private strategy state through its own [checkpoint logic](native/myrmeon-runtime/src/worker_checkpoint.rs). The economic sequence alone cannot establish that the strategy has recovered.

See the [Gateway restart and duplicate replay tests](native/myrmeon-runtime/src/recovery_gateway_tests.rs) and [Journal archive restart tests](native/myrmeon-runtime/src/journal_archive_restart_pg_tests.rs) for failure cases. The [architecture decision records](docs/adr/README.md) document design choices and their rationale.

[ADR 0009 · Forward recovery after LIVE principal writes](docs/adr/0009-ledger-forward-recovery.md)
