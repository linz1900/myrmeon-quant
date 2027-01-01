# Practical research workflows

## Reading results in development after 2.5.0

In Strategy center, open **Advanced tools** below the backtest list to look up an existing Shadow or Paper run with its 64-character lowercase hexadecimal run ID. For **Estimate fills from external samples**, select a sample and review the rules before locking the input. The locked run ID can be used to read the estimate later. Times in the rules are in seconds. These estimates are separate from platform backtests and real fills. Raw data is available on expansion. If an old report lacks required verification information, the entry remains listed. Rerun the backtest to obtain a new report.

## Find a registered dataset

In custom backtest setup, search by dataset ID, label, instrument or alias and submit the search. The list shows the matching count and pages of 50. Select the intended revision by ID and digest. Clear the search to see all entries. A failed read offers a retry, an empty catalog has no entries and a search with no matches retains its query. Catalog changes can move entries between pages.

## Choose the input before starting a run

For a repeatable comparison, record a public subscription or retain an API export. Select a fixed time interval and one clock convention. Review the coverage and gaps in **Data library**, then follow the instrument link to check readiness. Keep the selected revision and mapping with the run. Reusing a provider name alone does not identify a dataset.

Use [the market data workflow](capabilities/Market-data.md) for the desktop or [the dataset tools](../mcp/README.md#register-a-local-research-dataset) for programmatic validation. A reference feed can supply a signal while the strategy executes on a different approved market.

For a lookup by tool or command, open the [MCP and native command reference](command-reference.md). It lists arguments, scopes and effects.

Start with the local Myrmeon connection in your MCP host. On intentional entry use `get_session_context`. Frame a fresh question independently, then retrieve only relevant evidence. Refer to the [task guide](agent-operations.md) for recording and reporting. Use the host’s existing discovery results. Tool discovery and permission to use a tool are separate. For the server entry point, Python environment and operator-provisioned grants, see [Connect a client](../mcp/README.md#connect-a-client).

The [desktop Custom form](../desktop/README.md#registered-spot-inputs) can reuse a recorded Spot dataset and an exact registered strategy. For a local file, `list_datasets` can return its registered `sha256`. The value identifies the expected bytes. Submission still checks the source. Discovery does not download an archive or verify the contents.

A user can ask, “Which recorded BTC order books cover my study period?” Call `list_datasets`, select the matching venue, product, instrument and channel, then call `get_dataset_quality` with the returned dataset ID. Report the observed interval, available depth and gaps. The user supplies the research question; the MCP client selects the tools and passes structured arguments.

## Where a fact comes from

| Question | Owner and path to the agent | Source starting point in a checkout |
| --- | --- | --- |
| What did the market publish, and when could the strategy see it? | The Reader decodes wire messages, maintains the book and publishes cuts. Historical Replay decodes recorded inputs through a separate adapter. | `native/myrmeon-runtime/src/market_adapter.rs`, `native/myrmeon-market-state/`, `native/myrmeon-runtime/src/historical_adapter.rs` |
| Why did a strategy act, wait or stop learning? | The Worker owns live strategy state. The component registry defines the calculation. Replay drives components from its historical event loop. | `native/myrmeon-runtime/src/worker.rs`, `native/myrmeon-core/src/strategy/`, `native/myrmeon-runtime/src/backtest.rs` |
| Did an intent become an order or fill? | Trading Service runs the Economic Core and Gateway. The venue supplies the execution outcome; the economic Journal persists the resulting facts. Paper uses the simulated venue. | `native/myrmeon-core/src/core.rs`, `native/myrmeon-runtime/src/gateway.rs`, `native/myrmeon-runtime/src/journal.rs` |
| Where did a reported return come from? | Replay produces the simulated fills, ledger and valuation series. The local MCP stores the task identity and exposes the report to the client. | `native/myrmeon-runtime/src/backtest.rs`, `native/myrmeon-runtime/src/backtest_report.rs`, `mcp/myrmeon_mcp_reports.py` |

For example, when a signal changes after replay, first compare the recorded inputs and their available times, then the component outputs. When decisions agree but P&L differs, compare fills, fees, positions and the report's valuation basis. These checks locate the first divergent fact.

## Find what you need

| You need | Start here | If the answer is missing |
| --- | --- | --- |
| Market, instrument, channel or field | `list_market_sources`. For a connected Reader use `get_market_snapshot`. | Check the venue, product, instrument, channel, grant and Reader connection. Catalog support alone does not establish that a feed is running. |
| Historical data for a strategy | `list_datasets` → `get_dataset_quality` → `read_market_history`. For an operator-registered downloadable archive, use `prepare_backtest_data`. | Match **every** declared input alias. Inspect coverage, available time, depth, units, provenance and gaps. See [historical catalogs and downloads](../mcp/README.md). |
| A component, expression or learning model | `list_components` and `get_strategy_language`. | Read the installed component's version, parameters, outputs, warmup and recovery requirements. See [Candle](../mcp/CANDLE.md) for trainable models. |
| A backtest or its saved results | `list_backtest_versions` for reusable versions. `submit_backtest` → `get_task` → `read_backtest_result`. | Recover a forgotten task ID with `list_backtest_runs` under the same principal. Read outcome and quality even when the job has finished. Follow result pages to the end. |
| Paper orders, fills, capital or model progress | `get_strategy_versions` and `get_paper_strategy`. For Worker observations select the decisions section and the strategy version. | Check the strategy identity, version, connected Service and permissions. Review exception and quality records when inputs advance but decisions or learning stall. See [Paper lifecycle](../mcp/LIFECYCLE.md) and [fault observations](fault-observations.md). |
| An uncertain command receipt | `get_local_activity` with the original command ID, then `get_task` if a task exists. | Reconnect with the same principal and state directory. Keep the same ID and payload when retrying the same operation. |
| Storage or account configuration | `get_storage_usage` for configured archive roots. Local operators manage venue credentials via `myrmeon-control credentials setup` on Windows. | See [storage management](../mcp/README.md#local-storage-management) or [operator credential instructions](credentials.md). Only the operator enters secret material in the local credential window. |

### Find external historical data

When local recordings or registered datasets leave a material gap, identify the required instruments, time range, depth and event types. Check official venue APIs and archives, independent captures and other sources that can answer the question. Inspect a small sample or coverage manifest for the exact market and dates before committing to a download or purchase. Compare missing intervals, continuity, depth, update frequency, licensing and total acquisition cost.

For Binance research, start with [Binance Data Vision](https://data.binance.vision/) for free official daily or monthly K-line, individual-trade and aggregate-trade archives. Confirm the product, symbol, timestamp unit and checksum against the [official archive documentation](https://github.com/binance/binance-public-data). Myrmeon can register supported Spot and USD-M trade and aggregate-trade ZIPs directly. Verify the native format requirements before using other files from the portal.

For historical Binance L2 data, [CryptoHFTData's Binance archive](https://www.cryptohftdata.com/exchanges/binance) is an independent source of hourly Parquet for Spot and USD-M. Inspect actual snapshot and update coverage, known gaps and the provider's [current access limits](https://www.cryptohftdata.com/pricing). Convert compatible data to Myrmeon's native event schema before registering it for Replay.

When Polymarket research needs historical order books, these are leads to investigate. Verify current access and coverage for the particular market and date window.

| Source | What to inspect |
| --- | --- |
| [PMData](https://pmdata.dev/docs/historical-data-details/polymarket) | L2 snapshots and incremental changes, trades, and separate source and recorder timestamps. |
| [PMXT Archive](https://archive.pmxt.dev/Polymarket/v2) | Historical order book Parquet partitions. Check the relevant archive version and hourly coverage. |
| [Marketlens](https://marketlens.trade/polymarket-dataset) | Order books, trades and resolved outcomes. Public samples provide a starting point for schema and coverage checks. |
| [Vike](https://vike.io/data) | Historical order book and event data, including snapshots, depth changes and trades. Inspect market coverage and the available fields for the selected interval. |

For a prediction market, verify the condition and outcome token mapping for each file. For CTF inspection, keep the registered `negRisk` value and both original token IDs. Two additional collection reads must succeed at the same finalized block. If the mapping fails, check the market definition and provider support before using the result. Keep outcome discovery, share reservations and [finalized redemption receipts](adr/0157-redemption-recovery.md) separate. A determined payout alone does not release reserved shares. For book replay, verify a usable starting snapshot, depth and continuity of later updates. Keep venue event time, collector receive time and strategy availability time distinct. If receive or availability time is missing, record the limitation and any modeled delay explicitly. Expose outcomes and settlement observations only when they would have been known during the experiment.

Use authorized external tools to acquire, inspect or convert data when needed. Retain the source URL or dataset version, exact files and hashes, relevant license terms and the conversion assumptions. Register supported formats through the existing catalog and input bindings, check the decoded sample with `get_dataset_quality` and `read_market_history`, and use the verified inputs for Replay. If a provider's schema or timing cannot support the intended experiment, report the gap and limit the claims to the data that can be verified. [Register, acquire, inspect and replay history](capabilities/Market-data.md#register-acquire-inspect-and-replay-history)

For an isolated component-plan Replay with `mode` set to `PAPER`, a Polymarket `PREDICTION_CLAIM` and pUSD collateral, use a settlement only for the configured outcome. The following `prediction_settlement` value matches the synthetic winning example with an end time of 170 ns.

```json
{"available_at_ns":170,"evidence":"synthetic binary event 7","instrument":"pm.synthetic.yes","payout_per_share":"1"}
```

Use the exact base instrument and a payout from zero to one. Omit the observation when the outcome is unknown. A zero payout records a confirmed loss. A late fill report can leave `UNSETTLED_INCOMPLETE_EXECUTION` even with an observation. The `BACKTEST` request keeps the original three fields without `instrument`. This simulation cannot submit a redemption to a venue.

## Run a research experiment

1. Choose the signal sources and execution target independently. Use recorded data with the required channel and granularity. For Binance Spot, aggregate and individual trade feeds can describe the same executions. Summing their volumes double-counts overlapping trades. For prediction-market instruments and budget order units, see [Polymarket](../mcp/POLYMARKET.md).
2. Pass the bindings, component instances, execution scope and program to `compose_strategy`. An empty instance list is valid for a zero-indicator strategy. Retain the returned request and plan ID. Use `validate_strategy_manifest` to record the validation digest.
3. Call `submit_backtest` with a fresh command ID, the composed request, the catalog target ID and a dataset ID for each source alias. Specify the intended interval and initial capital. Declare any quality exception you deliberately accept and explain how it changes the question being tested.
4. Poll `get_task` by task ID. Inspect the native outcome, data quality and actual time coverage before comparing performance. In `read_backtest_result`, use the advertised field names. For paged output, follow `next_offset` and check the digest on the reassembled bytes. Preserve the dataset identities, strategy digest, window, initial state, fees and execution assumptions with the result.

For a study of prediction, record when each input and label became **available**. A missing venue timestamp is unknown. A fresh book snapshot can restore the current book while historical delta sequences remain incomplete. For an online learner, check inference count, mature labels and optimizer steps on both sides of a gap. Worker liveness alone cannot establish that the model is learning.

Choose a train/test split, walk-forward design or other method appropriate to the study. Identify where parameters were selected, which interval was held out and how many alternatives were tried when those choices affect your claim. A successful replay establishes what happened under its inputs and simulation assumptions. Claims about future performance require separate evidence.

When reporting performance, name the account currency, valuation convention, remaining open positions and fee assumptions. A best-bid mark on inventory is an estimate; the available depth determines the proceeds of an actual sale. Count fills, parent orders and closed trades separately. If you calculate a risk statistic yourself, record the return series, sampling interval and annualization convention. Report an undefined estimate as unavailable. Keep independently funded experiments separate when comparing strategies.

### Before using a result to choose a strategy

| Research question | What to check |
| --- | --- |
| Did both runs see the same book? | Record the venue, product, instrument, channel, source alias, generation and strategy availability time. A sparse delta identifies changed levels. Best bid, spread and depth imbalance require the reconstructed book at that exact event. A later snapshot can restore the current book but cannot establish the missing intervening path. Preserve raw deltas for studies of order flow. |
| What period did I actually study? | Record the requested interval, observable bounds for **each** input, any declared warmup and the first and last events processed for trading. Two observations a week apart establish two observations. Continuous coverage needs additional evidence. Count warmup samples separately. |
| When could this order affect the strategy? | Distinguish intent time, simulated venue arrival, simulated execution and report availability. Price and depth at arrival determine simulated execution. A strategy cannot spend the proceeds of a fill before its report is visible. Check outstanding orders and reservations at the end of the experiment. |
| Can I compare the profits? | For a partial close, identify the closed quantity, its entry cost, exit consideration, allocated entry and exit fees, fee assets and signed funding actually booked. Read the projection's fee and funding conventions before combining numbers. Opening fees still attached to inventory and unrealized P&L belong to different parts of the result. |
| Is the return economically executable under the chosen model? | Check initial and maintenance margin, the first observed breach, remaining positions and whether liquidation or funding cashflows were actually modeled. A funding-rate observation alone does not settle cash. A hypothetical continuation past an unresolved breach is a counterfactual. |
| Can the result be reproduced? | Retain the strategy version, effective parameters, exact input byte hashes, normalized stream identity, processed counts and outcome. A job can finish after a resource limit or on a shorter observed interval than requested. Compare the native evidence before ranking the run. |

When revisiting an old result, keep the original and link any derived result to its identity. Reproject from verified financial facts when only the reporting formula changed. Replay when inputs, visibility, execution timing, margin checks or a threshold used by a rule changed. Retrain from the last unaffected state when a corrected input or label entered a model update. A change to a displayed unit alone needs a metadata correction when the decision and training values are demonstrably identical.

### Trading costs and execution realism

Choose the assumptions that answer the research question. Zero fees and zero latency can isolate the predictive value of a signal. Label such a run as frictionless and keep its return separate from an estimate of attainable trading performance.

- Record three sources separately: the venue's instrument and fee rules, the account's actual fee tier or rebates, and the assumptions deliberately supplied for this simulation. A generic fee rate in a replay cannot establish an account's maker or taker rate.
- Inspect the simulated fills before adding a cost. A marketable buy that sweeps two ask levels already incurs the spread relative to the mid and the price difference across those levels. Charging those same amounts again understates the result. Competing orders, market impact and a maker's queue position require their own evidence or an explicit assumption.
- When execution matters, compare scenarios suited to the strategy. For example, keep inputs, initial balances and strategy fixed, then vary fees, the order's travel time or the delay before a fill becomes visible. Compare which orders filled, the quantities, fees, cash, open positions and subsequent decisions. Applying a fee or slippage adjustment to a completed P&L series is a sensitivity estimate. Only rerunning execution can show whether cash, margin, liquidity and later decisions still permit the same trades.
- With perpetuals, distinguish an observed funding rate from an actual signed funding cashflow. Report the model used for margin, the available marks and any first maintenance breach. Document the valuation and liquidation assumptions for remaining inventory or positions. In [PAPER perpetual recovery](adr/0156-paper-breach-recovery.md), use the first breach for the execution cutoff. Report later fills as account facts and keep their effect on the current position separate.
- Keep the effective fees, fee assets, delays, fill model, shared or independent liquidity, valuation basis and data limitations with each result. For a model the installed product does not supply, an Agent may use external code or its own research method. Link those assumptions and results to the native run and identify which outcomes the external calculation produced.

See the [research and execution parameter reference](research-parameters.md) for parameter owners, native defaults, configuration paths, and how to check the observable effect in the installed version.

### Reusing historical results from candidate d742502

The independent audit reproduced platform defects that can reverse a strategy ranking. Keep affected results marked for correction. A `COMPLETE` outcome records the engine's assessment of that run.

- Binance sparse depth updates produced incorrect absolute best prices, depth and imbalance in components. Component-plan Replay also ignored configured send and fill-visibility delays. Signals or executions that depend on these paths need a replay after correction.
- Invalid Spot asset mappings produced returns on idle cash. Spot realized P&L used inconsistent fee treatment, and Perp realized P&L could read zero after a profitable or losing close. For a completed run with sound identities and fills, the existing fills, fees and positions can support a corrected report.
- Perp margin and liquidation assumptions, legacy EMA research windows, B13 instrument and trading-grid bindings, and malformed Replay options have produced misleading outcomes. Establish which entry point and settings generated the result before reusing it.
- Candle price predictions could be labeled as ratios. Check the target's actual unit before interpreting coefficients or thresholds. Some native reports also need independent confirmation of input hashes and processed time bounds.

Funding observations, prediction-market resolution and freely available cash represent different facts. Check for actual funding or payout entries before counting those amounts as portfolio returns.

## Move an approved version to Paper

Use the validated request and its operator-issued approval in `submit_strategy_plan`. Read the installed version and actual Worker status. If the initial wait ended before readiness, follow the `request_paper_activation` procedure. Use `get_paper_strategy` to distinguish a proposal, an accepted order and an actual simulated fill. Keep the scoped STOP receipt when replacing a version. The exact approval, identity and reconnect fields are in [the lifecycle guide](../mcp/LIFECYCLE.md).

Research access, Paper deployment, venue account verification and real sending have separate grants or controls. When one is missing, report the operation, principal, resource and returned reason to the operator. Existing orders, fills, positions and unknown execution outcomes retain their economic responsibilities across a strategy stop or version change.

## Independent experiments

For a portfolio spanning multiple accounts, see [Cross-account returns for archived simulations](portfolio-returns.md). The examples cover registered local PAPER reports, timestamped transfers, historical pricing and partial coverage.

Use **Strategy center → Backtests & experiments**. All, Native backtest and External simulation share a paginated timeline. A native row opens its task. An external row shows the hypothesis, inputs, parameters, metrics, integrity checks and a link to the pinned Markdown. A report can link several experiments. Only actual task IDs in the report front matter or validated registration link to native receipts.

To migrate an existing study, leave the original report unchanged. Place a copy of its evidence under the same external `research-reports` root. Compute SHA-256 on file bytes. Call `register_research_experiment` with `preview: true` first. Check the proposed record and all verification states. Repeat with preview omitted to persist the exact payload. This example uses placeholders for the hashes.

```json
{
  "preview": true,
  "market": "Polymarket", "contract": "market-id / outcome-token", "direction": "Up",
  "status": "COMPLETE", "hypothesis": "Does a pullback remain profitable after fees?",
  "parameter_version": "v1", "parameters": {"minute": 7, "pullback": "0.05"},
  "window": {"start_utc": "2026-01-01T00:00:00Z", "end_utc": "2026-01-02T00:00:00Z"},
  "sources": [{"id": "public archive shard identifier", "sha256": "<input SHA-256>"}],
  "execution": "Trade-price estimate without visible book depth",
  "initial_capital": "100 pUSD", "fees": "historical coefficient per contract",
  "slippage": "0.01 pUSD per share", "latency": "2 seconds",
  "sample_size": 0, "metrics": {}, "result": "No eligible signals",
  "report": {"id": "prediction/study.md", "sha256": "<Markdown SHA-256>"},
  "evidence": [{"id": "prediction/evidence.zip", "sha256": "<evidence SHA-256>"}],
  "task_ids": []
}
```

Use UTC half-open intervals. Declare source IDs and hashes from the original acquisition. The server verifies local report and evidence bytes, not the content of third-party archives identified only by source metadata. Keep parameters and metrics compact (64 KiB total payload). Put full curves and raw results in the evidence. Do not include credentials. Failed, skipped or missing-data attempts use `FAILED`, `SKIPPED` or `MISSING_DATA` and a short documented reason. A stand-alone script or Replay run remains external.

Read back `read_research_experiment` with the returned `experiment_id`, then use `list_research_experiments` with `report_id` and verify the identical ID. The default list is external. Use `source: "ALL"` or `"NATIVE"` and pass the returned `before` object unchanged for the next page. Retry an identical registration to recover it. Include `parent_id` when revising a rule or window. Retain prior revisions and identify post-hoc changes. A missing file or digest mismatch invalidates that reference. Preserve the record and recover the original bytes or issue a revision.

See [recording and validation](../tools/research/polymarket/README.md#workbench-and-mcp) for the public Reader and held-out cost comparisons.

## Paired execution estimates

Use [frozen prediction studies](../tools/research/polymarket/README.md#frozen-prediction-studies) to replay each cash path independently and compare common signals separately. Inspect sampling bias, unsettled costs and skipped opportunities before attributing performance. Keep native results, later-book estimates, trade proxies and archive midpoints distinct.

## Reviewing an entry

In Strategy center, open Backtests and experiments and select the experiment title. Entry review displays the chosen direction, the two recorded signal observations when present, the simulated delay, additional wait for evidence, estimated purchase or skip reason, fees and later outcome. Change the scenario or filter by outcome to inspect individual signals. For Down signals only, the signal rule uses one minus the Up midpoint. Quote and size already refer to the chosen side. A supplied direction can lack the original observations. Price adjustments apply to the estimate, not the displayed ask. The horizontal axis measures seconds from the signal. Diamonds show signal references. Bid and ask observations retain their own timestamps. The steps below the chart show the original decision and financial record.

For an older experiment, inspect the registered assumptions first. If it has a verified evidence ZIP, choose the archive and an explicit CSV group. An archive can contain other experiments. Check its sample, rule and mode against the report before using any row. Missing values stay blank or show a dash. Historical simulations and trade proxies do not prove executable liquidity. The viewer accepts recognized ledger headers only, reads in memory and never extracts archives. ZIPs over 64 MiB, more than 128 CSV members, combined CSV size over 48 MiB or more than 512 groups are outside this preview.

For the same read-only view via MCP, use `read_prediction_study` with the study's `run_id`, `scenario` and optional `reason`. For legacy evidence use `read_research_experiment` with the registered `experiment_id` and `ledger_page` set to `{"evidence":0}` for the first evidence reference. Add the chosen group ID as `group` and page by `offset` in steps of 20. Omit `ledger_page` to read the ordinary experiment record.

Native Replay shows up to 100 orders and the first eight reported fills per order. See the exact report for longer logs. Timestamps in the overview are UTC to milliseconds. Open the row for the original precision. A marker on a verified trade series identifies the order interval only. The rest of that interval can contain later trades. No trigger rationale is inferred from a fill or a later price.

## Event-time review

In **Strategy center → Backtests and experiments**, select a frozen study to review a single signal. In a native report, select an order and choose **Review order**. The desktop shows one event at a time. Replay history is decoded only on request. The ordinary verified trade chart still shows candles where available. Result-only records keep their structured review.

For custom charts or comparisons across events, an agent can call the read-only MCP tool `read_event_study` and plot the returned data. Choose exactly one of the following inputs. Substitute real IDs from the experiment or report.

| Source | Example input | Zero |
| --- | --- | --- |
| Frozen cohort | `{"run_id":"<run digest>","scenario":0,"event_id":"<market>","group":"all","step_ms":30000}` | Recorded signal time |
| Native Replay | `{"task_id":"<task>","report_sha256":"<whole report digest>","event_id":"<logical_order_id>","step_ms":1000}` | Order creation, which may follow a signal |
| Registered custom evidence | `{"experiment_id":"<experiment>","offset":0,"series":"mid","step_ms":1000}` | Declared signal time |

Obtain the complete report hash from `read_backtest_result` without a field and the order identity from `orders_log`. Prices use Replay availability time with the recorded rebase. A separate layer shows each market or ready numeric component. Fill prices appear only on the matching instrument, product and venue. Price edits alone cannot establish an executable book. Unverified series are omitted with a status. If the frozen input or method changes, only the checked export remains available. The analysis cannot submit an order, register a dataset or run a strategy.

The MCP aggregate covers the entire selected scenario or order log, independent of the single-record page and its reason filter. Use `group` to select `all`, `entered`, `skipped` or `unknown`. External studies also allow `won` and `lost` where outcome evidence exists. In a frozen study, entry means an estimate and unknown means an unsettled estimate. For Replay, entry requires positive filled quantity. Unresolved orders remain separate. Choosing a group by its outcome is retrospective.

Each of 12 half-open bins takes the last available observation per event. The final pre-event bin supplies the baseline. Events lacking it cannot contribute, even if they have later observations. Missing intervals stay empty and declared gaps block changes across them. Prices show side-adjusted changes in basis points. Book series use midpoints except for next-book cohorts, which use the selected outcome's ask. Indicators and probabilities use differences in original units. Inspect per-bin counts and coverage, since membership can vary. The range is the 25th to 75th percentile. The graph describes observations and does not establish causation or investment returns.

Delay comparisons use the frozen common quote set with identical signal anchors, fee rule and markup. Each member needs an eligible quote at every delay, strictly before expiry, observable close and the holdout end. The comparisons report shared sampling times and mean fee-inclusive unit cost differences relative to the selected scenario. The capital simulation can skip a quoted opportunity. Inspect `quote_checks` alongside the row's `funding` events to distinguish eligibility from the wallet decision.

For a trade proxy, the estimate uses the first observation at arrival or during the wait. The chart retains independent trades in visible time and, for tied observations, in the supplied trusted sequence when complete. Conflicting tied prices or sizes without that order produce an `AMBIGUOUS_TRADE` skip and a chart gap. The last observation in an aggregate bin can differ from the first observation used for an estimate. Review the [trade input conventions](../tools/research/polymarket/README.md#prepare-once) before supplying identity or sequence fields.

### Research beyond supported charts

Use `research_hints` from `register_backtest_dataset` or `get_dataset_quality` as suggestions for presentation. They describe candidate layers, candle eligibility and limitations discovered in the existing quality pass. A missing layer does not rule out analysis. Inspect coverage, depth, sequencing, visibility and the actual decision window before using the existing Replay workflow. A chart never establishes fill eligibility.

Keep original text, news, survey responses, weather observations, annotations and other inputs in their original form. Use approved external analysis methods and register the report and checksum-pinned evidence with `register_research_experiment`. This works without any time series, market-data conversion, order or chart. A native dataset registration is only needed for native Replay. Preserve failures, missing fields and uncertainty. Never invent timestamps, trading decisions or numeric values to make a chart appear.

For a flat CSV, JSON array or JSONL evidence attachment, you can map columns once with `parameters.event_mapping` at registration. For an existing experiment, pass the same object as `mapping` to `read_event_study` alongside `experiment_id` for a temporary view. This does not modify the original experiment. Use the zero-based evidence index, never a filesystem path. For example, the first attachment may contain forecast records available at `published_at` in Unix seconds.

```json
{
  "evidence": 0,
  "time": "published_at",
  "time_unit": "s",
  "events": [{"at_ns": 1700000000000000000}],
  "series": [
    {"field": "forecast_temperature", "type": "numeric", "unit": "°C"},
    {"field": "rain_probability", "type": "probability"}
  ]
}
```

Use the time the observation became available to the strategy. Do not substitute an earlier occurrence time. Choose an explicit unit from `s`, `ms`, `us` or `ns` and supply ordered observations. Event anchors and gap endpoints always use integer nanoseconds. Omit side and status for non-trading events. Their price changes are unsigned by trade direction. To study trades, declare a side for every event and supply the observed status. Do not combine neutral and directional events in one view.

The optional mapping supports numeric, probability, price, trade and book series. A book mapping uses `{"type":"book","name":"Quotes","bid":"best_bid","ask":"best_ask"}`. Unmapped source columns remain intact. The viewer lists skipped series in `omitted` and keeps other valid layers. A bad clock or unverifiable file invalidates that projection. The viewer inspects up to eight series in a file of up to 8 MiB and 100,000 tabular rows. These limits apply to the chart only. Evidence integrity and native execution checks still apply.

### Optional series for other research

One registered evidence file ending in `.events.json` can provide observations for an external experiment. Use the existing experiment registration preview and SHA-256 procedure. Each series describes its format once. No point-level chart tags are required. The timestamps below are illustrative integer nanoseconds on the same availability clock.

```json
{
  "schema": "myrmeon-event-series/1",
  "clock": "available_at_ns",
  "events": [{"at_ns": 3000000000, "side": "BUY", "status": "entered"}],
  "series": [
    {"name": "mid", "kind": "BOOK", "points": [[2800000000, 10, 11], [3200000000, 11, 12]]},
    {"name": "score", "kind": "INDICATOR", "points": [[2700000000, -0.1], [3100000000, 0.3]]}
  ]
}
```

Use BUY or SELL, an entry status of entered, skipped or unknown, and optional result won or lost for entered events. Use unique names. Sort observations by availability time. BOOK rows contain time, bid and ask. PRICE, TRADE, INDICATOR and PROBABILITY rows contain time and value. Optional `gaps` contain pairs of start and end times. File hashes verify bytes. The provider remains responsible for the declared clock and coverage.

The local preview accepts up to 10,000 events, eight custom series in 8 MiB and 128 gaps per custom series. Native reads use up to four supported market sources, 1,000 observations per source across the requested span, six numeric components and eight fill markers. A history limit omits the affected layer rather than computing statistics from a partial page. Individual traces show up to 240 points with counts, and at most 40 gap markers. Batch statistics use the underlying observations before display thinning.

## Reading results in 2.5.0

Older runs may remain listed without a verifiable report. Rerun the backtest to generate a new report. Shadow and Paper results use the run ID. External simulation estimates use a separate, fixed input and do not represent live executions.
