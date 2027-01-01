# Myrmeon capability manual

## Reading a market row

| Question | Evidence |
| --- | --- |
| Does this build implement a capability? | The Markets table shows support for each operation. |
| Is a feed current? | Select an instrument and inspect the subscription, channel, depth and last valid event. |
| Is a period usable for research? | Check the specific capture or import, timestamps, continuity and compatible Replay input. |
| Can a strategy or user submit an order? | Check the selected account, original grant, contract, current resources and individual order dependencies. |

A market can support Live while a particular account is unconfigured or stopped. A reference feed can be fresh without offering execution. Opening the directory issues no order or subscription. See [market and recorded data](docs/capabilities/Market-data.md) and [execution protection](docs/execution-protection.md).

## Contract charges and read-only recovery

The original contract shows unresolved order counts and [recorded fill fees](../plans/2.5.0/evidence/engine/contract-ledger.md#follow-up-on-recorded-charges-and-open-orders) by asset. The [post-RC01 Spot summary](../plans/2.5.0/evidence/engine/contract-spot-history.md) also reports net fill movements, original lots still in this book and order reserves. A history page behind the selected Service status cannot display these amounts. The order remains readable. Transfers and shared debt remain at book level. A [stopped PAPER Service](../plans/2.5.0/evidence/engine/stopped-observation.md) can distinguish a locally observed refusal from a gap without renewing authority.

## Original contract history in private development

**My orders** links an attributed strategy order to read-only orders, fills, individual fees and accepted or rejected decisions under **My contracts**. A [two-version desktop check](../plans/2.5.0/evidence/engine/contract-ledger.md) used frozen local history. The complete contract balance, charge and obligation views remain in development.

## Account orders in private development

**My orders** includes personal and strategy activity from a registered personal account service. The [order guide](docs/manual-live.md#finding-the-original-strategy-in-250-development) explains how to inspect original ownership. A missing account index leaves the list incomplete.

A complete wallet statement must include previously settled funding, even if the payments offset. Disputed history can leave net performance unavailable. [Funding continuity](../plans/2.5.0/evidence/engine/funding-history.md) covers two controlled books.

## Linear perpetuals

Quantities represent base assets. Set `initial_margin_bps` and `maintenance_margin_bps` together under `perp` or `domain.perp`. For example, 2,000 and 500 mean 20% initial and 5% maintenance margin. The [mode comparison](../plans/2.5.0/evidence/engine/perpetual-mode-comparison.md) shows how a rate can affect a decision without creating a funding payment. The Replay report identifies the missing funding settlement and liquidation models.

## Reverted redemptions

If a redemption failed after your wallet paid a network fee, realized net profit remains unavailable while ownership of that fee is unresolved. No shares are burned and no proceeds are credited. Any existing reservation remains in place. [Review the receipt and pending balance](TROUBLESHOOTING.md#redemption-reverted-after-paying-gas).

## Reading perpetual results

A strategy can have a confirmed close and still be waiting for account reconciliation. In that case gross profit, attributed fees and booked funding may be available while net profit is unavailable. [Check the account history](TROUBLESHOOTING.md#perpetual-net-profit-is-unavailable) before comparing strategies. A published funding rate alone creates no cash movement.

## Check a local market before running a strategy

To manage imported tables, open **Market data → Imports**. The [large Bar workflow](LOCAL-CASH.md#large-bar-files) supports Agent discovery, original field access and historical reads with an explicit visibility cutoff. To search instruments for a local study, open **Strategies → Backtests → New backtest → Local data**. Narrow the list by data source or venue and select a row. **View data** shows observation statistics. **Run backtest** runs the strategy configured for that feed. These results are temporary. No run is queued.

Use **Settings → General → Local instruments** to distinguish listings with the same symbol. Select a venue and check the data timestamp. **Details** shows whether each operation is supported, configured, allowed in this session and ready. A listing can have valid data and still lack the fee schedule or settlement calendar needed for a simulation.

**Reload** reads the local file again. It does not fetch quotes, reset an account or place an order. If the file changes, the page clears the previous selection and filter. The page is read-only. See [local market setup and execution](LOCAL-CASH.md#local-market-catalog) for the private SDK and operator workflow.

In the source candidate, [custom data](docs/custom-observations.md) feeds typed observations into the native plan. [Custom strategies](docs/custom-strategies.md) use a linked registry, a staged Python file or an independently compiled Rust executable. See [manual contracts](docs/manual-live.md) for desktop review and order controls.

Myrmeon 2.2.0 adds public market discovery, cross-source Shadow and virtual series Paper. Rolling execution supports up to 288 windows under a separate, expiring series approval. Managed outcome subscriptions and future-window recovery require explicit configuration. Real-money execution remains unverified. See [interval series](docs/interval-series.md).

**Current AI permissions:** Desktop → Settings → **AI 权限** exposes four switches including default-off `live_read` for selected local observations. The other switches are `research` (行情与回测), `paper` (Paper 策略管理, auto-enables research) and `live_proposal` (only `propose_contract` into Agent proposals). The old user-facing deploy/control/capital/risk/execute_once scopes and their MCP tools are retired from `tools/list`; native operator CLI and desktop functions remain. Paper submission and activation reuse their existing authority. Resuming a paused strategy still requires the applicable approval references. See [MCP setup](mcp/README.md#ai-access-model-current).

Use [Start here](START-HERE.md) and [Install](INSTALL.md) for first deployment, [AGENTS.md](AGENTS.md) for workflows and [Release notes](RELEASE-NOTES.md) for this package's evidence and limits.

| Need | Reference |
| --- | --- |
| Market products, channels, exact fields and clocks. Public source access, historical formats, catalogs, downloads, archives and Parquet | [Market and recorded data](docs/capabilities/Market-data.md) |
| The compiled component registry, fixed-point rules, mathematical expressions, versioning, Candle structure, training options and recovery | [Strategies and learning](docs/capabilities/Strategy-and-learning.md) · [Research parameters and valuation](docs/research-parameters.md) · [Candle examples](mcp/CANDLE.md) |
| Backtest, Paper, native Live boundaries, financial responsibility, persistence, recovery, credentials, logs, cleanup and CPU | [Modes and operations](docs/capabilities/Modes-and-operations.md) · [Paper approval lifecycle](mcp/LIFECYCLE.md) · [Operator credentials](docs/credentials.md) |
| Tauri workbench, local configuration and data availability | [Workbench](docs/capabilities/Workbench.md) |
| MCP discovery and permissions, independent Backtest service, task status, cancellation and result pagination | [Command reference](docs/command-reference.md) · [MCP setup and requests](mcp/README.md) |
| Repeatable sample research, supervised Paper lane and local Live inspection | [Install and operate](INSTALL.md) · [Release qualification](RELEASE-NOTES.md) |
| Adopted methods and Strategy Operations, continuous strategy execution, reviewed Live strategy expiry, order lifetime and local pacing | [RSI Workspace](RSI-WORKSPACE.md) · [Native lane procedures](docs/lane-operations.md#native-execution-and-live) · [Trading parameters](docs/runtime-options.md#lane-preparation-and-exchange-pacing) |
| Shared Live ledger, personal orders, strategy limits and compatibility with deprecated `capital_management` approvals | [Desktop workflow](docs/manual-live.md) · [Account upgrades and rollback](docs/live-account-upgrades.md) |

The user package ships the machine-readable Paper installation request envelope and example under `interfaces/`. Exact tool fields, component descriptors and strategy-language examples are advertised at runtime by the MCP server (`tools/list`, `get_strategy_language`, `list_components`); each native executable documents its syntax with `--help`. These describe available entry points. Capability discovery is separate from verification; the release notes state the checks performed for this package.

Capability status varies with configuration. The release records the native executables it ships and the checks performed for the package; see [Release notes](RELEASE-NOTES.md). Public adapters and Candle also appear in the compiled discovery inventory. A Live venue path requires external authorization, accounts and venue-specific checks under the operator's local conditions. Report the actual state when an input, permission, process or observation is unavailable. [Evidence from preceding implementations](docs/capabilities/Baseline-evidence.md)

Polymarket Live account onboarding supports the official owner-signed Polygon wallets. Signer, funded address and CLOB signature type are bound before approval, with independent collateral and public positions reads. [Polymarket account and execution routes](mcp/POLYMARKET.md)
