# Start here with Myrmeon

## Choose a first task

- To try the software without a trading account, open **Strategies → Backtests → New backtest → Packaged example**. Review the example and select **Run synthetic example**. The empty strategy library also opens this setup. Opening it does not start a run. Find individual results under **Backtests** and saved research reports under **Reports**.
- To record prices, open **Market data → Data sources**. Choose a supported source, instrument and channel, then select **Start recording**. The recorder manages the connection. Supported standalone public feeds need no trading account.
- To inspect recorded or imported data, open **Market data → Data library**. Filter by capture or import and [check data readiness](docs/capabilities/Market-data.md) before choosing a backtest period.
- To check a trade, use its original request in order history. Open **Settings → Accounts** for exchange connectivity, current resources and local Service status. [Interpret a pending order](TROUBLESHOOTING.md#when-an-order-result-is-unknown) before considering a new request.

Use the Windows x64 ZIP and its matching SHA-256 from the [latest release](https://github.com/linz1900/myrmeon-quant/releases/latest). Follow the instructions in that ZIP for your installed version. GitHub shows the last change to each file in the repository listing. The release tag and the package manifest identify the build.

Already installed? Say **Myrmeon** in your connected Agent. Ask separately to open the desktop, inspect data or resume a study. [Agent entry](AGENTS.md)

For a first installation or upgrade, have your Agent read [INSTALL.md](INSTALL.md) before setup. Connected Paper and Live need PostgreSQL 16. You can keep your current database arrangements or ask about [managed startup and recovery](docs/postgres-service.md).

Myrmeon is local quantitative research and trading infrastructure for an operator and their AI agent. Use it to inspect live and recorded market data, compose and train strategies, run native backtests, and operate approved Paper strategies. The Windows x64 package includes the native Release binaries, a local Tauri desktop workbench and a stdio MCP server. `RELEASE-MANIFEST.json` records the build identity, and the internal `SHA256SUMS` covers the package files. [Release notes](RELEASE-NOTES.md)

1. Choose [the installation path for your workflow](INSTALL.md#choose-what-to-install). Reuse compatible runtimes and keep the program, configuration and user data separate.
2. For research and Backtest, set up only the interfaces you plan to use. For connected Paper or Live, [configure the Journal database](INSTALL.md#postgresql-for-connected-paper-and-live). For an existing workspace or trading lane, follow [Migration](docs/MIGRATION.md).
3. Follow [Operate a Myrmeon lane](docs/lane-operations.md) for your chosen workflow. Start with the built-in synthetic research catalog and the independently hosted Backtest service. Use the supervised offline Paper sample if the operator has provisioned local PostgreSQL and approved simulated strategy deployment.
4. Use the controlled native profile for protocol verification against an independent local peer. For production, use the venue-specific Live profiles and the private credential, verification, review and execution steps. Record which checks were verified in each mode. [Release notes](RELEASE-NOTES.md)

Download the Windows ZIP and its checksum from [GitHub Releases](https://github.com/linz1900/myrmeon-quant/releases). Initialize with the selected Python 3.12 environment. For research, connect a local MCP host and read the adopted Skills when relevant using `read_research_method`. For trading, start with the [native venue profiles](docs/lane-operations.md#native-execution-and-live) and [trading parameters](docs/runtime-options.md#lane-preparation-and-exchange-pacing). A one-off instruction does not authorize starting a rule that can place more orders later. Use [the shared Agent entry](AGENTS.md) for interactive or unattended work and Strategy Operations.

Get the operator's authorization before administrator installs, system or database changes, data deletion, retention changes or strategy deployment. Venue authentication, private account reads, real sending authorization and actual trading each need operator authority. Have the operator enter secrets in the private native window. The AI client needs its own installation and scoped local grant.

The user ZIP plus the listed official runtime dependencies are sufficient to install locally. The source is available from the public repository for builders. [Release notes](RELEASE-NOTES.md) state what was verified for this package.
