# Research tools

Use [myrmeon_source.py](myrmeon_source.py) to publish [custom observations](../../docs/custom-observations.md).
[IntentMenu](myrmeon_intents.py) compiles bounded actions for Python and standalone Rust.
[The Rust SDK](rust-strategy/src/lib.rs) connects a separately built executable to Replay and Paper.
See [build and verification](../../docs/custom-strategies.md#standalone-rust-process).

For custom strategies start with [the three-way example](../../examples/custom-strategy/README.md).
[myrmeon_strategy.py](myrmeon_strategy.py) drives native offline Replay from Python.
[prepare_paper_callback.py](prepare_paper_callback.py) stages the same trusted
callback for an isolated [Paper Worker](../../docs/custom-strategies.md#paper-with-the-same-python-source).
For approved PAPER pause recovery see [user-defined strategy staging](../../docs/custom-strategies.md#recovering-a-user-defined-paper-strategy).
The [Python callback](execution_score.py) and [external Rust example](rust-strategy/examples/execution_score.rs)
implement the same [state declaration](execution_score.json). Review the program and dependencies before use.
The local PAPER Python host runs trusted code with the user's permissions.
[myrmeon_export.py](myrmeon_export.py) converts a restricted decision tree to native
rules before composition. Neither tool needs account credentials.

The Windows distribution includes these utilities under `tools/research/`. Run them with the prepared Python 3.12 runtime. Install DuckDB in the research environment when reading PendulumFlow Parquet directly. The release includes Myrmeon's native Reader and Replay executables.

For clocked research see the [Shadow timing and execution summary](../../docs/interval-series.md#shadow-execution-comparisons).

| Market | Tool |
| --- | --- |
| Binance Spot and USD-M | [Tardis BTCUSDT top-25 snapshot import and native Replay](binance/README.md) |
| Public series | [Multi-source reference feeds and simulated wallets](../../docs/interval-series.md) and [timing summary](interval_summary.py) |
| Polymarket | [Reader recording, archived data import and segment Replay](polymarket/README.md) |
| Polymarket | [Frozen holdout and transaction-cost comparisons](polymarket/README.md#holdout-and-transaction-costs) |
