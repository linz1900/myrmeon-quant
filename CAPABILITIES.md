# Myrmeon capability manual

In the source candidate, [custom data](docs/custom-observations.md) feeds typed observations into the native plan. [Custom strategies](docs/custom-strategies.md) use a linked registry, a staged Python file or an independently compiled Rust executable. See [manual contracts](docs/manual-live.md) for desktop review and order controls.

Myrmeon 2.2.0 adds public market discovery, cross-source Shadow and virtual series Paper. Rolling execution supports up to 288 windows under a separate, expiring series approval. Managed outcome subscriptions and future-window recovery require explicit configuration. Real-money execution remains unverified. See [interval series](docs/interval-series.md).

**Current AI permissions:** Desktop → Settings → **AI 权限** exposes three switches: `research` (行情与回测), `paper` (Paper 策略管理, auto-enables research) and `live_proposal` (only `propose_contract` into Agent proposals). The old user-facing deploy/control/capital/risk/execute_once scopes and their MCP tools are retired from `tools/list`; native operator CLI and desktop functions remain. Paper strategy management needs no manual approval_ref or delegation command. See [MCP setup](mcp/README.md#ai-access-model-current).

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
