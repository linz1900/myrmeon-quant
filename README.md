<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/myrmeon-logo-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/myrmeon-logo.svg">
    <img src="assets/myrmeon-logo.svg" alt="Myrmeon Quant" width="660">
  </picture>
  <h3>AI-Native Quantitative Research &amp; Trading Platform</h3>
  <p><strong>Research · Learn · Backtest · Trade</strong></p>
  <p>
    <strong><a href="https://github.com/linz1900/myrmeon-quant/releases/latest">Download Windows x64</a></strong> ·
    <a href="RELEASE-NOTES.md">Release notes</a> ·
    <a href="#quick-start">Quick Start</a> ·
    <a href="#personal-trading-and-strategy-permissions">Trading Permissions</a> ·
    <a href="#architecture">Architecture</a> ·
    <a href="#local-execution-benchmarks">Performance</a> ·
    <a href="INSTALL.md">Documentation</a> ·
    <a href="README_CN.md">简体中文</a>
  </p>
  <p><strong>Windows x86-64</strong> · PolyForm Noncommercial License 1.0.0 · Local-first</p>
</div>

**Myrmeon Quant 2.5.1 for Windows x64** · [Release notes](RELEASE-NOTES.md) · [Start here](START-HERE.md) · [Supported operations](CAPABILITIES.md)

## Two ways to use AI with Myrmeon Quant

Quant handles the computation. Its local engine processes market data and runs backtests and paper trading simulations. Choose how you want to direct the research.

1. **Use your existing coding agent.** Connect Codex or another MCP-compatible client to [the Quant MCP server](INSTALL.md#install-and-connect-from-an-agent). Query data, run experiments and inspect results in your usual workspace.
2. **Use [Myrmeon Colony](https://github.com/linz1900/myrmeon-colony).** This standalone financial research agent was built specifically for Myrmeon Quant. It calls your chosen model through an API and uses MCP to work with Quant. Parent coordinates the investigation, Ants test ideas and Meta independently reviews the evidence.

Markets separates support from current conditions. Open Data sources to choose an instrument and start recording. Search recordings and registered imports in Data library. Coverage, integrity and eligibility for replay are separate checks.

**Agent access** now includes [public recording, Paper controls and optional private local queries](mcp/README.md#tools-added-for-251). Live reads and proposals are independent and off by default. Check the most recent client connection in Settings.

**Order recovery** keeps a missing order under its original ID and retains its funds and fee allowance. A different request can use the remaining verified resources, including on the same instrument, when its own permissions and dependencies allow it. [How recovery works](docs/lane-operations.md) · [Order identifiers](docs/controlled-execution.md) · [Python and Rust PAPER recovery](docs/custom-strategies.md#recovering-a-user-defined-paper-strategy)

**Windows x64** · [Compare declarative, Rust and Python strategies in Replay and Paper](docs/custom-strategies.md). [Estimate exit costs](docs/wind-down-design.md), [track linked exits in the Journal](docs/local-order-groups.md) and [simulate coordinated reductions](docs/exit-schedule.md).

Myrmeon also supports [custom observations](docs/custom-observations.md), a [standalone Rust strategy project](examples/custom-strategy/process/src/main.rs) and [desktop order entry and contract import](docs/manual-live.md). Build the strategy separately and bind its executable by digest. The independent process uses the same native risk checks and ledger.

The desktop combines research, Paper and personal Live. After account and PostgreSQL setup, open Live trading to enter an order, import a contract or review an Agent proposal. Trade directly without switching Windows accounts or running an Agent. Agent requests for Live orders and changes are drafts. Once you confirm, the native engine runs independently. [Workflow and limits](docs/manual-live.md)

Activating a new personal account sends no order. Confirm each ticket separately. Withdraw a waiting request or cancel a working order by its original ID. After a disconnect, use that ID to check the original request. Do not resubmit it with a new ID to work around a missing response.

One personal service can host reviewed Binance Spot symbols, Polymarket outcomes or fixed one-way USD-M strategy assignments within a product. Strategies share the account ceiling and track allocations separately. Recovery requires independent venue evidence and preserves consumed tickets. [Account reuse and recovery](docs/manual-live.md#reuse-a-personal-account)

**Research and operations** · [Compare public price feeds and execution costs, follow rolling markets in Shadow or Paper](docs/interval-series.md), and [restart selected components after a crash](docs/lane-operations.md#optional-child-process-restart). Automatic restart is optional and grants no trading permissions.

## Why Myrmeon?

> **The goal of this project is to put the research tools of professional quant teams within reach of individual traders.**

Myrmeon Quant is a source-available, local-first platform for quantitative research and algorithmic trading, powered by a **native Rust trading engine**. It brings market data, strategy development, machine learning, backtesting, and live execution together on your own computer.

Work with an AI agent to explore markets, test hypotheses, and develop strategies, or let it pursue a research question independently. You can authorize it to manage Paper strategies or submit Live proposals. Your data, accounts, and trading permissions stay under your control.

The aim is simple: **better research, less repetitive engineering.**

Beyond this practical goal, Myrmeon grew out of a broader research question: **How can intelligence find pockets of predictability in financial markets, where uncertainty is the rule rather than the exception?**

Financial markets offer a particularly challenging environment for exploring this question: conditions change, useful signals can disappear, and the outcome of an experiment is often difficult to interpret. One direction worth pursuing is to give AI agents the freedom to explore, learn, and revise their approaches within an environment that provides reliable financial accounting, clear trading permissions, and sufficient execution performance. Instead of prescribing a particular strategy or research method, Myrmeon aims to provide the infrastructure for that exploration.

By recursive improvement, we mean a process in which people and their AI agents learn together. Agents refine their research methods through experiments and feedback. With each iteration, people learn to ask better questions, guide exploration, weigh evidence, and decide when to change course. Myrmeon aims to make those decisions easy to revisit and improvements possible to verify, so both can carry what they learn into the next experiment.

## What can you do with Myrmeon?

**Personal trading has three entry points.** An agent can research, backtest and draft a ticket. You choose the account, review the terms and confirm in Myrmeon. Delivery to the inbox only acknowledges receipt of a draft.

<img src="assets/01-research-workflow.svg" width="100%" alt="Enter an order, open an Agent proposal or paste a contract. Confirm in Myrmeon.">

**Without MCP**, ask an agent for complete JSON following the [contract examples](examples/manual-live/README.md). Copy just the JSON into **Import contract**, review the account, market, side, amount, expiry and strategy permissions, then confirm. Keep credentials out of contracts. After a disconnect, look up the original request before retrying.

## Quick Start

In the development candidate, an empty strategy library opens the [packaged example](START-HERE.md) on request. Review it before running. If a list fails to load, retry the list without resubmitting the task.

### Let your AI agent set it up

If you use Codex or another local coding agent, paste in the following prompt:

```text
Install Myrmeon Quant from https://github.com/linz1900/myrmeon-quant.
Read INSTALL.md and AGENTS.md, then install the latest official release.
Set up the desktop app and MCP to use the same local environment,
and run the included example backtest.
Preserve my existing data. Ask me only if you need my permission
or credentials to continue.
Do not enable live trading or use real funds.
```

### Install it yourself

1. Download the Windows x86-64 package from [GitHub Releases](https://github.com/linz1900/myrmeon-quant/releases) and verify its checksum.
2. Follow [INSTALL.md](INSTALL.md) to initialize Myrmeon and launch the desktop app.
3. Connect your agent as described in the installation guide. See [AGENTS.md](AGENTS.md) for how to use the Parent, Context Management, and Strategy Operations Skills.
4. Say **Myrmeon** to enter interactive mode. Ask separately to open the desktop or run the included backtest with synthetic data. You don't need an exchange account or real funds to try it.

You don't need a Rust or frontend development toolchain to use the prebuilt release. Paper and Live trading require a local PostgreSQL Journal. The desktop, MCP server, and CLI share the same installation and user data. See the installation guide for the full requirements.

Use a fresh ConfigRoot for this edition and a fresh dedicated database for connected Paper or Live. You can reuse a compatible Python 3.12 x64 environment and your existing DataRoot, including reports, user-authored Skills, and raw files. [Existing installation guide](docs/MIGRATION.md)

## AI-native research and continuous improvement

**Research should build up knowledge, not just a collection of backtest results.**

In an ant colony, complex patterns of cooperation emerge as individual ants follow a few simple, strict rules and exchange signals locally. For Myrmeon, that raises a practical question: what should one agent leave behind so another can pick up the work? A failed experiment, the evidence behind it, and a note about what remains uncertain can give the next agent a place to start.

<p align="center">
  <img src="assets/02-continuous-improvement.svg" alt="The Parent sets research questions and evaluates findings. After the first round of ongoing research, an independent Meta-Researcher follows the evidence and can flag concerns. Agents reuse shared tools and test changes to their methods." width="100%">
</p>

The **Parent** coordinates research and loads experiment guides and handoff templates on demand. After the first round of ongoing work, hosts that support delegation can launch an independent **Meta-Researcher**. It chooses what to investigate, traces why decisions changed and offers advice without holding up research.

Within a session, the Parent reuses the same Meta-Researcher across tasks when the host and access scope allow. In a new session, an independent agent can follow [local research notes](RSI-WORKSPACE.md#independent-observation-and-reuse) to resume an open question without loading an entire conversation.

Before building a tool, agents check relevant platform capabilities and the shared tool index. Existing workspaces can [compare and adopt the new methods](RSI-WORKSPACE.md#independent-observation-and-reuse) while retaining local revisions.

**Context Management** helps agents resume relevant work. **Strategy Operations** guides deployment and strategy management.

The current RSI framework gives agents a starting point for improving their research methods: they can use experimental feedback to revise their Skills, compare approaches, and retain earlier versions. Supported strategy models can learn incrementally from new market observations while they run.

### Interactive and unattended work

Work interactively with your agent, or give it a goal, scope, and time limit for unattended work. The agent host or scheduler must stay active for ongoing research. Deployed native strategies run independently of the agent, MCP server, and desktop app.

Reports preserve the evidence behind research findings. Your reports, research memory, and custom Skills remain yours and are preserved across supported upgrades. Agents should flag gaps in the evidence, not invent results.

[Agent guide](AGENTS.md) · [RSI charter](RSI-CHARTER.md) · [RSI workspace](RSI-WORKSPACE.md) · [Strategies and learning](docs/capabilities/Strategy-and-learning.md)

## Personal trading and strategy permissions

<img src="assets/03-account-ledger.svg" width="100%" alt="Personal orders need individual confirmation. Strategies need an approved contract. Both share the account limit, with funds, open orders and fills attributed separately.">

Personal orders and strategies share an account ledger and an overall limit. The ledger tracks funds, orders and fills separately for personal trades and each strategy. **A ledger entry grants no trading authority.** To activate a new personal account, verify the wallet and limits in the desktop. Confirm each order separately. Review strategy budgets, scope and expiry separately. An Agent proposal cannot change or cancel a personal order.

**Breaking change requiring a fresh start.** [Reconcile the exchange and preserve old data](docs/live-account-upgrades.md). Omit `capital_management`. Use [Funds & risk](docs/desktop-funding.md) to review budget and expiry. See [cash book rules](docs/cash-books.md) for explicit transfers.

**Account funding in 2.5.1.** New ordinary personal Binance Spot and registered Polymarket strategies can use account cash as orders arrive. Omit `initial_allocation` to avoid prefunding a new book. Existing contracts keep their funding terms. Add another eligible strategy in its own confirmation without stopping the first. See [the review steps](docs/desktop-funding.md#start-a-cash-strategy), [desktop changes](docs/post-250-review.md) and [validation scope](VALIDATION-2.5.1.md).

[Live account upgrades and rollback](docs/live-account-upgrades.md) · [Agent permissions](mcp/README.md#ai-access-model-current) · [USD-M wallet requirements](docs/lane-operations.md#authorize-a-dedicated-binance-usd-m-account)

## Supported markets and trading modes

| Market | Market data |
| --- | --- |
| **Binance Spot** | Order book snapshots and updates, quotes, aggregate trades, and individual trades (by subscription) |
| **Binance USD-M perpetuals** | Order books, quotes, aggregate trades, mark and index prices, and funding rates |
| **Polymarket** | Order books, quotes, and trades for individual outcomes, plus public market discovery |

The three execution markets use the same research and execution infrastructure, with accounting and trading rules appropriate to each market. Data availability and market access depend on the venue and source. See [supported order types](docs/capabilities/Strategy-and-learning.md#venue-native-orders).

| | Backtest | Paper | Live |
| --- | --- | --- | --- |
| **Market data** | Historical | Live or controlled inputs | Live |
| **Execution** | Historical simulation | Simulated exchange | Authorized exchange connections |
| **Capital** | Simulated | Simulated | Real, with explicit authorization |
| **Best for** | Testing an idea | Testing a running strategy without risking money | Trading real funds |

The three modes share core strategy and accounting logic, with different clocks and execution models. View data, strategies, reports, and trading records in the desktop app. Review and confirm Live orders in the desktop app. [More about execution modes](docs/capabilities/Modes-and-operations.md)

## Market data and reproducible research

| Task | Where to go | What to check |
| --- | --- | --- |
| Find a market | **Markets** | Compare feature support and current conditions. Check linked accounts for local service and sync status. |
| Record a feed | **Data sources** | Choose instrument, channels and depth. Start recording directly. |
| Review stored data | **Data library** | Search recordings and registered imports. Check coverage and gaps before replay. |

A skill that reads a vendor API can export UTF-8 CSV or JSON Lines for the [local import workflow](docs/capabilities/Market-data.md#bring-data-from-an-api). The [research API](mcp/README.md) can validate a retained source and register its mapping. Continuous streaming requires a supported feed adapter. OKX and Bybit reference feeds supply observations only. They do not create an execution connection.

Collect market data without running a strategy. Browse public market snapshots, recent observations, and historical records. Myrmeon supports compressed raw archives, normalized JSONL and Parquet datasets, and imports of existing local datasets or verified remote files.

Experiments retain the information needed to reproduce them: data sources and timing, quality checks, strategy versions, and parameters. Backtests can account for fees, execution delays, bid-ask spreads, visible liquidity, and supported partial fills. Missing data and valuations are flagged rather than silently filled in. Observed funding rates are kept distinct from actual funding payments.

The simulator does not currently model passive order queue priority, market impact caused by your own orders, liquidation, or general historical funding and prediction-market payout settlement. See [market data](docs/capabilities/Market-data.md), [research parameters](docs/research-parameters.md), and [simulation limits](docs/capabilities/Modes-and-operations.md).

### Research before returns

A trading strategy appeared to deliver a 50% return in 62 out of 69 historical backtests. With an apparent success rate of nearly 90%, it looked like a promising candidate for deployment.

Using Myrmeon, an AI agent investigated what was behind those results.

- Were the tests independent? The 69 backtests contained only 44 distinct trading paths, many of which shared the same market conditions. A single bull market could account for multiple apparent successes.
- Would the strategy survive a different starting date? With identical parameters and the same end date, starting in January 2024 produced a 22.25% return. Starting just three months later resulted in a 6.53% loss.
- Where did the profits actually come from? In a separate attribution test, a single market trend generated 59.68 USDT in gross profit, exceeding the combined gross profit of 52.38 USDT across all holding periods. Every other period combined lost money.

In another experiment, an AI-generated strategy plugin appeared profitable until testing with Myrmeon revealed a look-ahead bias. The strategy had access to information that would not have been available when its trading decisions were made. Once that error was corrected, the apparent edge disappeared.

These are precisely the kinds of problems Myrmeon is designed to help agents uncover. An agent can challenge its own assumptions, investigate unexpected results, run controlled experiments, and retain what it learns for future research.

A strategy that fails under scrutiny can be just as valuable to the research process as one that succeeds.

### Discipline before execution

Myrmeon does not allow AI agents to place orders directly. Before an agent can put a trading idea into action, it must express that idea as a strategy contract. The contract defines how the strategy makes decisions, how it uses capital, and the conditions under which it operates. Once approved by the user, the execution engine carries it out.

I see an interesting parallel between emotional trading in humans and overfitting in machine learning. A trader who abandons a strategy after a few losses and a model that adapts too closely to recent observations may be making essentially the same mistake. Both are giving too much weight to too little evidence.

AI agents are susceptible to this tendency as well. Their ability to construct convincing explanations can make it particularly difficult to distinguish genuine insight from a reaction to noise.

A strategy contract makes the decision-making process explicit, traceable, and open to revision. When something goes wrong, we can revisit the assumptions, examine the evidence, and improve the strategy.

**A good decision can lose money. A bad decision can make money. We should hold ourselves accountable for the decisions we make, not simply the outcomes they produce.**

## Architecture

### How live orders run

<img src="assets/04-system-architecture.svg" width="100%" alt="Manual orders and approved strategies share risk checks, execution and confirmed fills.">

Personal tickets need no research process. Deployed strategies operate within their approved contracts. An unknown write retains its reservation while the engine checks the original identity. Positions update on verified fills.

### Incremental Polymarket personal account updates

<img src="assets/06-incremental-updates.svg" width="100%" alt="Refresh changed orders and outstanding obligations. Rebuild the index on restart.">

Incremental updates reduce repeated history scans on the trading thread. The observer still checks receipts against the current balance cut. External orders affect capacity without creating strategy returns.

The Rust engine separates market data collection, strategy computation, order execution, and persistence. Continuous strategies can react to market data without waiting for AI agents or routine management operations. The desktop app uses Tauri and React, and the local MCP integration uses Python.

Financial calculations use fixed-point arithmetic. The included Candle build runs on the CPU. Optional CPU affinity settings and further technical details are documented in [Capabilities](CAPABILITIES.md).

See [runtime options and defaults](docs/runtime-options.md) for optional recovery and runtime features.

## Local execution benchmarks

**The 2.3.1 candidate processed 24,576 simulated spot orders locally.** Time from scheduled arrival to processing the final simulated report was **0.2584 ms at the median** and **0.4284 ms at p99**. Of the 15 orders that took over 1 ms, 10 fell in run 10.

<img src="assets/05-local-performance.svg" width="100%" alt="Twelve local spot order runs. Every run had a p99 below 1 ms. The slowest order took 3.2207 ms.">

| Path | Orders | p50 (ms) | p95 (ms) | p99 (ms) | Max (ms) | Over 1 ms |
|---|---:|---:|---:|---:|---:|---:|
| Simulated fill | 12,288 | 0.2305 | 0.3058 | 0.3955 | 3.2207 | 6 |
| Accept and cancel | 12,288 | 0.2735 | 0.3500 | 0.4632 | 2.6172 | 9 |
| **Combined** | **24,576** | **0.2584** | **0.3341** | **0.4284** | **3.2207** | **15** |

The probe schedules one limit buy per millisecond, alternating simulated fills and accepted orders followed by cancellation. The timer includes scheduling delay, admission, reservation, simulated reports and settlement. It excludes strategy computation, durable journal writes, network traffic and exchange processing. Live trading latency cannot be inferred from these figures.

<details>
<summary>Reproduce the experiment</summary>

We used commit `b742d90`, Rust 1.100.1 in release mode, Windows x64 and an Intel Core i7-14650HX. With dependencies cached, run the following command 12 times from the source tree’s `native` directory.

```sh
cargo test --release --locked --offline -p myrmeon-core --lib t17_order_lifecycle -- --ignored --nocapture --test-threads=1
```

Each process warms up on 256 orders and reports eight batches of 256. Keep all 12 runs. Sort the last field of each `ORDER` row in nanoseconds and use nearest-rank percentiles. Even slots in column 3 are fills, odd slots are cancellations. The chart shows each run separately. The table pools individual orders across all runs.

</details>

<details>
<summary>Earlier 2.1.1 benchmark from market data relay to a simulated venue</summary>

The two experiments time different paths. Their results cannot establish a speedup between versions.

| Market | Feed interval | Scored orders | p50 | p95 | p99 | Max |
|---|---|---:|---:|---:|---:|---:|
| Binance Spot | 12 ms | 10,032 | 1.445 | 1.645 | 1.971 | 3.832 |
| Binance Spot | 1–5 ms | 23,408 | 1.282 | 1.846 | 2.714 | 6.744 |
| Binance USD-M | 1–5 ms | 10,032 | 1.380 | 1.861 | 2.615 | 10.365 |

Latency in milliseconds, measured on a local 2.1.1 candidate with EMA(3,8), risk controls enabled and warmed TLS connections. Timing starts at market data relay and ends when the simulated venue receives the full order request headers. Feed intervals were fixed at 12 ms or randomized over 1–5 ms. Figures exclude public network latency, exchange acknowledgement and fills.

</details>

## Future directions

The current platform lays the groundwork for further research. Three directions stand out:

- **Higher trading performance.** Reduce latency, improve throughput, and make execution more consistent on personal computing hardware.
- **More flexible machine learning components.** Support a wider range of models and learning methods, and make them easier to integrate, combine, and extend within trading strategies.
- **Recursive self-improvement (RSI) in financial markets.** Explore how to structure and evaluate RSI in an exceptionally unstable research environment, where market regimes change and feedback is noisy. Investigate which forms of research, learning, and iteration can produce meaningful improvements that hold up as conditions change.

## Availability

The official prebuilt release targets **Windows x86-64**. You can try building from source on Linux or macOS, but neither platform has been fully validated. There are no official packages or announced release dates for either platform. See [GitHub Releases](https://github.com/linz1900/myrmeon-quant/releases).

Backtesting, paper trading, and selected Live and ledger workflows have been tested in controlled environments. These tests do not cover real private-account qualification, real-money orders, or successful retrieval of live trading history from real accounts. See [release notes and limitations](RELEASE-NOTES.md).

## Documentation & development

| Topic | Where to start |
| --- | --- |
| Installation and updates | [Start here](START-HERE.md) · [Installation](INSTALL.md) · [Requirements](REQUIREMENTS.md) · [Upgrade and rollback](docs/MIGRATION.md) |
| Agents and research | [Agent guide](AGENTS.md) · [RSI workspace](RSI-WORKSPACE.md) · [MCP](mcp/README.md) · [Research parameters](docs/research-parameters.md) |
| Markets and strategies | [Capabilities](CAPABILITIES.md) · [Market data](docs/capabilities/Market-data.md) · [Strategies and learning](docs/capabilities/Strategy-and-learning.md) |
| Trading operations | [Lane operations](docs/lane-operations.md) · [Credentials](docs/credentials.md) · [Runtime options](docs/runtime-options.md) · [Command reference](docs/command-reference.md) |
| Release and support | [Release notes](RELEASE-NOTES.md) · [Troubleshooting](TROUBLESHOOTING.md) |
| Engineering | [Architecture](https://github.com/linz1900/myrmeon-quant/blob/main/ARCHITECTURE.md) · [Decisions](https://github.com/linz1900/myrmeon-quant/blob/main/docs/adr/README.md) · [Roadmap](https://github.com/linz1900/myrmeon-quant/blob/main/ROADMAP.md) · [Testing](https://github.com/linz1900/myrmeon-quant/blob/main/TESTING.md) · [2.3.1 validation](https://github.com/linz1900/myrmeon-quant/blob/main/VALIDATION-2.3.1.md) |

Have an idea, found a bug, or want to contribute? Open an issue on GitHub. For bug reports, include the version you're running, the market and mode, and enough sanitized evidence to reproduce the problem. Never share API keys, private keys, account credentials, or personal trading records.

## Risk and licensing

Myrmeon is research and trading software, not investment advice or a promise of returns. Trading involves risk. You are responsible for your strategies, account permissions, and the capital you put at risk.

Myrmeon is released under the [PolyForm Noncommercial License 1.0.0](LICENSE). Third-party components are distributed under their respective licenses.

## Support the project

If you find Myrmeon useful, give the repository a star. Feedback, research ideas, and contributions are welcome.

To follow new releases, select **Watch → Custom → Releases** on the [GitHub repository](https://github.com/linz1900/myrmeon-quant).

[⭐ Star on GitHub](https://github.com/linz1900/myrmeon-quant) · [View Releases](https://github.com/linz1900/myrmeon-quant/releases) · [Report an issue](https://github.com/linz1900/myrmeon-quant/issues)

## Get in touch

Myrmeon’s [source code is available for noncommercial use](LICENSE). For commercial licensing, architecture reviews, or custom deployments, email me at [linjim1900@gmail.com](mailto:linjim1900@gmail.com).

I’m exploring Staff Engineer and Founding Engineer roles, especially at the intersection of AI and trading. If you’re building in this space, DM me or email [linjim1900@gmail.com](mailto:linjim1900@gmail.com).

---

<div align="center">
  <strong>Myrmeon Quant</strong><br>
  Developer: <a href="https://github.com/linz90">Linz</a> · <a href="mailto:linjim1900@gmail.com">linjim1900@gmail.com</a><br>
  Copyright © 2026 Linz
</div>
