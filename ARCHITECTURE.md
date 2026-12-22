# Myrmeon architecture

**English** · [简体中文](ARCHITECTURE_CN.md)

[ADR 0021 · Recovering a candidate switch](docs/adr/0021-candidate-maintenance.md)

[ADR 0020 · Cash contracts and external workers](docs/adr/0020-cash-worker.md)

[ADR 0019 · Account order history](docs/adr/0019-account-activity.md)

[ADR-0018 · Market fee ownership](docs/adr/0018-market-fees.md)

[ADR-0017](docs/adr/0017-order-inputs.md) defines the market inputs for fixed limits, continuous contracts and restart reconciliation. Receipt queries read the original request without issuing an order.

[ADR-0016](docs/adr/0016-contract-funding.md) describes initial funding and activation under a single review. The native account owner retains all writes.

[ADR-0015](docs/adr/0015-risk-journal.md) covers local emergency evidence and recovery. The desktop shares a read-only service query. Funding validates its own authority, freshness and binding. Account selection cannot activate a writer.

**Journal liveness** · The transport thread sends `JOURNAL_PING` after 20 s idle. The server checks its dedicated connection with `SELECT 1`. `JOURNAL_PONG` never advances a receipt or durable cursor. Unresponsive connections follow the existing reconnect and replay path.

Routine control status omits historical performance. The desktop combines the selected account’s strategy readings locally. On a failed service check or legacy registration, the bridge may check the bound local database endpoint with a 200 ms connection budget. This read cannot launch a writer, change approvals or authorize a transfer. [ADR-0014](docs/adr/0014-status-history.md)

## 2026-12-21 · Owner risk controls · Unreleased candidate

The existing operator, ownership, revision, journal and receipt checks remain in force. LIVE strategy commands bind the funding grant ID, current generation and financial revision. Policy edits need no unexpired funding grant and cannot restore revoked authority, move funds or send orders. Delegated selections keep their existing scope and tightening constraints. [ADR-0011](docs/adr/0011-owner-loss-controls.md)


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

The [funding bridge](desktop/bridge/funding_bridge.py) resolves the selected account and the existing service. A personal Binance Spot or Polymarket account verified under [ADR 0010](docs/adr/0010-prediction-principal.md) can authorize and move principal between its own books. This grants no trading, contract, profit management, risk management or delegation rights. Personal Polymarket accounts reuse the same service status read. The [account snapshot](desktop/bridge/funding_view.py) projects verified quote assets, other assets and order exposure. Observations confer no authority and do not establish strategy balances. Other personal Live accounts retain the read-only health view. Controlled Binance spot loopback and Paper each have their own permitted actions. The desktop keeps the exact reviewed plan, records the attempt before dispatch and reconciles an uncertain result by the original command ID. Only the Service can post economic changes. [ADR 0007](docs/adr/0007-desktop-funding-reviews.md) describes permissions, side effects and receipt handling.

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

## 2026-12-21 · Dynamic cancellations and profit evidence · Unreleased

[ADR-0012](docs/adr/0012-desk-cancellation.md) The owner can cancel an identified cash strategy order under its current contract, including after expiry, revocation or renewal of the same Grant. Cancellation reuses the service deadline, contract, allocation, grant generation, order revision and journal receipt. Automatic wind-down still requires a lease and approved exit terms. Group exit readiness checks the lease too.

The bridge previously used a revolving counter that could omit POL costs. Core now checks the existing settlement indexes. For revolving books the bridge takes only book_realized_profit as net profit. quote_realized_net preserves the quote result. Older replies missing the evidence yield no net value.

## 2026-12-21 · Fill ordering and Windows regression

Polymarket retains native fill IDs for deduplication. Recovery sorts verified fills collected together by block height and numeric log index. Polling orders only the receipts for one order in the current pass, still bounded to two transactions. Existing journal entries are unchanged. Live arrival across polls and orders, and correction after FIFO lots have already been consumed, remain unresolved. Identical principal commitments under every arrival order have not been demonstrated.

## Archive an unused Polymarket service · unreleased

A new configuration folder alone cannot release the wallet binding. Reuse the existing account, funds and catalogue locks. Keep network reads outside the catalogue lock. Commit the retired registration and fresh slot in one protected catalogue replacement. The old revision cannot load or authorize the new opening. Other accounts keep their rows. A legacy v1 review file stays untouched. After explicit archival, new reviews use a separate v2 file if v1 exists. Existing v2 records remain authoritative. No ledger, cash or approvals move. [ADR-0013](docs/adr/0013-polymarket-handoff.md)
