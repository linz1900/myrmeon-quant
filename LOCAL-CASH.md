# Add a private cash listing

## From a vendor API to a local dataset

Fetch the permitted response in the calling skill, extract records and retain the original file with the provider and listing identity. [A sample quote table](docs/capabilities/Market-data.md#bring-data-from-an-api) illustrates the source columns. Declare price and quantity units and distinguish exchange time from observation time. [Retain the source](#retain-and-find-source-fields) before registering a projection. The receipt identifies that revision. A later download is a separate input.

## Volume tiers in covered local simulations

For a covered listing with multiple tiers, set `"tier_basis":"local-listing-turnover/1"` beside `fee`. Keep this field absent for a single tier. Count filled quote principal since this wallet opened on this listing, across all strategies. The highest reached threshold applies at submission and remains fixed until the order ends. Ignore unsettled delivery as a second source of turnover. The report shows `fee_tier` per evaluated order and `fee_turnover` for the wallet. Preserve the original opening and event history for recovery. Imported opening volume and rolling volume are unsupported. See [order examples](native/myrmeon-core/tests/covered_matching/turnover.rs) and [portfolio reporting](docs/portfolio-returns.md).

## 29 December 2026 UTC · Reviewed private development paths

The following interfaces use synthetic local inputs. Use the digests of the reviewed documents and preserve the originals.

- `myrmeon-reader --stream-local-market HEADER_SHA256` reads the pinned reference stream. Source identity includes the declared units and period. A new generation needs fresh coverage. A reference update cannot supply executable liquidity.
- `myrmeon-trading-service --local-covered-paper WORKSPACE LANE WORKER_SHA256 HEADER_SHA256 HEAD_SHA256` runs the covered local portfolio with a pinned Worker. It checks wallet ownership and the reviewed start again before publishing an active head. A final `PENDING` retains obligations when the input ends. Keep the head and associated files together.
- `myrmeon-trading-service --local-cash-paper REQUEST_SHA256 THROUGH [PRIOR_SHA256 [PAGE_SHA256]]` consumes canonical JSON lines for a `local-cash-paper/1` request and optional prior cut and charge page. It accepts supported late quote fees and exact full reversals against provable original unsold lots. Retain every cut for reconstruction. The simulation does not persist a database owner or contact a gateway.

These paths have different persistence guarantees. A file-backed wallet, a finite replay and a managed PostgreSQL account cannot substitute for one another during recovery.

## Private FX balances · 29 December 2026

For `cash-fx/1`, call `local_fx_performance` with the same arguments as `local_security_performance` below. The `currencies` result maps each strategy to both currency rows. Each row reports its opening and posted amount, queued reservation, pending payable and receivable, free and reserved cash, economic units and marked value. Reserved cash includes both queued orders and unsettled payments. Economic units equal posted units less payables plus receivables. Only free units are immediately available.

An opening in the base currency leaves that strategy's opening quote value and P&L unavailable, even after conversion. An unavailable closing rate leaves the affected value and overall equity unavailable. See [the two-currency example](../plans/2.5.0/harness/check_fx_performance.py).

## Local backtest balances · 29 December 2026

The local study result distinguishes orders still waiting to arrive from fills awaiting delivery. The counts may differ. For covered security and FX backtests with only quote cash at opening, P&L is the marked final equity less the opening balance. Pending legs and fees are already included. A missing mark leaves equity and P&L blank. Opening balances in another currency leave P&L blank because no opening conversion is assumed.

For a security, total net P&L combines delivered sales, pending sales and unrealized P&L. Open cost includes the remaining entry fees. Posted fees are part of total fees. Never subtract either fee figure from net results again. Stale marks hide total and unrealized P&L while delivered sales remain visible. Only aggregate results appear in the desktop.

For a private `cash-security/1` report returned by `run_local_market`, call `local_security_performance` with `data_root`, `catalog_sha256` from discovery, `market_id`, the same `operation` and the unmodified `report`. Supply `clocks_ns` only for a delivery report, using its exact history. The result includes `strategies`, `total`, the original input identity and mark sources. Keep wallet and strategy details private. The SDK now rejects observation, program or clock identities that differ from the selected request. Repeating the witnessed cut retains the same identity.

## Consistent market availability · 29 December 2026

Local-only LIVE stays unavailable. When market status and operation flags disagree, the SDK returns `LOCAL_MARKETS_UNAVAILABLE`. Refresh the original catalog and check that Replay and the client are compatible. A valid stale market is still a readable description, with affected actions disabled. Research scope cannot request PAPER execution.

## Typed research inputs

Keep the provider file in its original format when permitted. Select one of eight [typed event definitions](tools/research/myrmeon_market_types.py) for computation. Use the [Agent procedure](mcp/README.md#register-a-local-research-dataset) to inspect and validate a retained source. The source identity, event time, earliest visible time, units, quality flags and schema version travel with each row. Use `visible_rows(root, receipt_sha256, as_of_ns=cut)` from [the dataset SDK](tools/research/myrmeon_datasets.py) to exclude later observations.

| Kind | What a consumer can use | Boundary |
| --- | --- | --- |
| Bar | Period end, open and close, optional high and low together, optional volume | Preserve missing prices. Unknown volume units disable volume calculations. |
| Trade | Transaction ID, price, quantity and reported side | Unknown side is distinct from a sale. |
| Quote | Best bid and ask with sizes | A spread is observable. Available liquidity still needs a simulation model. |
| BookSnapshot | Ordered price levels and quantities | A full snapshot is distinct from an incremental update. |
| BookDelta | Sequence, side, price and absolute size | Zero removes a level. Rebuilding a book requires an anchor and contiguous deltas. |
| FundingRate | Signed fraction and period | An observation creates no ledger entry. |
| CorporateAction | Cash dividend or new shares per old share | This projection does not adjust a position. |
| CustomObservation | Named numeric observation and unit | No executable side effect. |

The research projection accepts one identity and type per table. Top-level provider, source, symbol, venue and listing columns must agree with the declaration on every row, regardless of capitalization in the column name. Map vendor-specific identity columns explicitly. Map an explicit visibility column or declare a modeled nonnegative delay. A modeled clock is flagged. Files can use different column names. A changed definition or a new unit requires a fresh mapping review. Inline inspection does not retain a source. Only retain files that may be stored for research.

### Large Bar files

For a licensed local UTF-8 CSV, keep the original file and its expected SHA-256. Open it in binary mode at the beginning and pass it to `project_bar_csv(program_root, source, mapping_json, expected_raw_sha256)` in the dataset SDK. Use a private temporary directory with space for all normalized rows. The context manager yields a summary and a temporary JSON Lines stream after the entire input passes. Close the context to release the stream. Apply the visibility cutoff before using a row in a historical study.

Use LF or CRLF between records. Each group includes the header and up to 4,095 new bars within 4 MiB. Replay checks the previous bar again at the next boundary. The output contains each source row once. The summary lists columns kept only in the original. See the [batch example](../plans/2.5.0/harness/check_bar_batches.py). Offline conversion alone creates no library entry. For a searchable import, call `retain_bar_csv(root, stream, expected_raw_sha256=pin, provider=provider, source=source, symbol=symbol, venue=venue, listing=listing)` on the binary file. Use the returned `receipt_sha256` in the [Agent procedure](mcp/README.md#register-a-local-research-dataset). This path indexes the entire CSV in groups. The general-purpose `retain_table` inspector still accepts at most 4,096 rows and 4 MiB per table.

The original and normalized records appear separately under **Market data → Imports**. Both identify the same original bytes. Use `read_local_fields` to inspect original columns, including unmapped columns. For a historical study, use `read_dataset_rows` with a visibility cutoff on the normalized receipt. For a sequential SDK study use `iter_visible_rows(root, receipt_sha256, as_of_ns=cut)`. Supply integer nanoseconds in Python. See the [complete Agent example](../plans/2.5.0/harness/check_bar_library.py). The library does not add an execution profile.

## Backtest several listings with one balance

Use the operator SDK with 2–32 registered security or cash FX profiles. Use the same source, venue, account, quote currency, funding, freshness settings and cutoff for every member. Each book sequence must start at one. Only zero arrival delay is supported. Member order breaks ties when books become visible together. An earlier fill can reduce the next order's budget.

Set `schema` to `dataset-portfolio/1`, `members` to the ordered list of `dataset-market/1` profiles and `tie_order` to `VISIBLE_THEN_MEMBER`. Supply `clocks_ns` in strictly increasing order after the first book. Avoid book times and the market cutoff. Include the delivery date if you want to see settled proceeds.

Call `dataset_portfolio_capabilities` with the dataset root, program root, profile, paper flag and operation. Keep the returned `binding_sha256` for `expected_sha256` on `run_dataset_portfolio`. Use BACKTEST with paper false or PAPER with paper true. For a private export, use `prepare_dataset_portfolio` and check the separate `program_sha256`. Keep the export private. Hiding a dataset later does not revoke an exported copy. See the [working example](../plans/2.5.0/harness/check_dataset_portfolio.py).

## Settle pending trades after a replay

For registered security and cash FX strategies, retain the exact original selection and the digest returned by `dataset_result_sha256(result)`. Keep the clock list empty initially. Read the next due time in `result["pending"]`. Use the [operator SDK](tools/research/myrmeon_datasets.py) with the same arguments used for `run_dataset_market`.

1. Call `settle_dataset_market(root, program_root, **args, prior_sha256=pin, prior_clocks_ns=times, at_ns=due)`. All times are integer nanoseconds. Leave the original market cutoff unchanged.
2. On success, retain the returned digest and updated times together. Append a time only when it advanced. Repeating the current time with its matching evidence returns the same report. After a lost reply, retry from the last retained pair.
3. Check the ledger and pending list. A posted delivery does not establish a fresh market price. Stop once the pending list is empty. Do not use this procedure to fill a queued order.

See the [recovery example](../plans/2.5.0/harness/check_dataset_delivery.py) and [cash FX sale](../plans/2.5.0/harness/check_dataset_fx.py). The 1,023rd distinct delivery clock must settle all remaining obligations.

## Run a strategy on a registered order book

Start with a licensed, normalized BookSnapshot dataset. Use the [Python example](../plans/2.5.0/harness/check_dataset_strategy.py) with a private program directory and a separate local data directory. This is an operator SDK procedure. No additional file in the market catalog is required.

1. Call `get_dataset_capabilities` for the normalized receipt. If present, `profile_check` identifies the schema and active revision to check. Registration alone leaves execution disabled.
2. Supply a `dataset-market/1` profile with that `receipt_sha256`, integer `revision`, `receive_clock` set to `VISIBLE_UPPER_BOUND` and one `market` from the version 2 catalog. Omit the entire `reference.rows` field. Set `reference.as_of_ns` in integer nanoseconds. Include the funded simulation profile and strategy for economic runs.
3. Match the exact provider, alias, venue and listing. Spot uses the native symbol and BASE size. Securities use the base symbol and SHARES. Cash FX uses the base symbol and BASE size. For EUR/USD use EUR with the exact pair listing and USD price unit. Keep the original vendor identifier in the archive. All three models require the specified quote currency.
4. Call `dataset_market_capabilities(root, program_root, profile=profile, paper=paper)` in [the SDK](tools/research/myrmeon_datasets.py). Use the host's effective scope. Check the selected operation under `markets[0].operations`. Pass the returned `binding_sha256` as `expected_sha256` to `run_dataset_market` with the same arguments and `operation` set to OBSERVE, BACKTEST or PAPER.
5. Keep the profile, binding and result together. Refresh the selection after a restore. If Replay changes, repeat validation and registration with the new binary.

The receive clock is an upper bound, not a measured network delay. Explicit visibility and consecutive visible snapshots are required. Normalized tables may contain 4,096 rows but the generated market catalog must still fit in 1 MiB. A missing profile, stale tape or unsupported rule can prevent simulation. A pending delivery remains outstanding.

## Local market catalog

The catalog lets a strategy distinguish instruments that share a ticker and check whether a simulation can use the recorded data. The private operator, SDK, desktop and MCP read the same file under `<data root>/markets/local-catalog.json`. Use synthetic inputs in a disposable root. Leave credentials and live endpoints out of it.

### Register an instrument

1. Start with the [six-entry example](../plans/2.5.0/harness/check_market_catalog.py) and [test procedure](TESTING.md#local-market-discovery). The UTF-8 document has schema `local-market-catalog/1` and an array called `markets` with 1 to 64 entries. The entire file must fit 1 MiB. Each entry has a unique `id`, a `reference` and optionally a `simulation`. Keep the combination of venue and listing unique even when symbols collide.
2. For a new cash venue, follow the [local adapter](../plans/2.5.0/harness/local_quote_adapter.py). Its `entry()` converts a synthetic tuple feed to normalized books. It maps native code `8042` to listing `r-42` on `paper-river`, with explicit LIME and USD units, a 0.5 price tick, 0.1 quantity step and a 20 basis point fee in USD. The adapter runs outside the engine. Append its returned entry to `markets`, validate the staged document and replace the local catalog as one file. The next query sees the change. Copying a Python module alone does not register it.
3. Use `local-depth-inspection/1` for cash. Keep the version history consistent across entries. To enable a simulation, use `local-spot-profile/1` with the funding, strategies, limits and binding from `local-cash-run/3`. Omit mode, rows, as-of time and listings. These come from the selection and reference. Bind the same source explicitly under `local:simulation`.
4. For a dated instrument, pair `local-session-inspection/1` with `local-covered-profile/1`. Supply the same source alias and generation, `levels-ioc/1`, strategy bindings and a `local-delivery/1` account without a mode. Its single listing must match the reference with the additional fee policy and settlement delay. Calendar identity and revision must identify the same schedule everywhere. A missing fee or settlement date can block both runs while data remains visible. An unsupported economic model needs separate implementation and tests.

### Select a run

Query `local-markets` in the private operator. Check the venue, listing, time, operation and reason. Save `capabilities_sha256` from the report. The `catalog_sha256` field covers only the original file bytes. Use `run-local-market river BACKTEST --expected-sha256 HEX` with the report digest in place of `HEX` after registering the example. Other operations are `OBSERVE` and `PAPER`. Apply `--research-only` consistently to both commands to exclude Paper.

In the [Python SDK](tools/research/myrmeon_markets.py), call `local_market_capabilities` with keyword arguments `program_root`, `data_root` and `paper`. Call `run_local_market` with the same arguments plus `expected_sha256`, `market_id` and `operation`. A changed catalog or scope requires a fresh review. Use a new selection after removal or rollback. A run starts an isolated experiment with the configured strategy. No market order input, persistent shared account, production connection or live permission is provided.

### Select the source separately from the venue

The [multi-source example](../plans/2.5.0/harness/check_market_catalog.py) builds `local-market-catalog/2` with `InstrumentCatalog`. Use `define` once for the venue, listing, display name and versioned specification. Use `add_feed` once per provider feed. The observation carries the independent source alias, sequence, time and books. The optional simulation profile must bind that same alias. Stage the result of `document()` and validate it with native Replay. This Python builder does not register any live adapter.

Version 2 permits multiple feeds for the same listing. Each `(venue, listing, data_source)` must be unique. All feeds for that listing must agree on name, current terms and calendar. Each alias must identify one provider. The engine applies the same quality and profile checks to third-party and local data. A stale feed cannot borrow the fresh book of another feed. The version 1 report and its original digest remain readable.

## Retain and find source fields

Use a private `<data root>/markets/imports` directory for the following local SDK calls. Retain source bytes before decoding. A capture, an import receipt and a configured simulation profile are different objects.

1. For a file with no mapping yet, call `retain_table(root, raw, format="csv", provider="Local feed", source="tape-1", symbol="SPY")` from [the data catalog](tools/research/myrmeon_data_catalog.py). UTF-8 CSV and JSON Lines retain the original bytes and index all recognized leaf paths. For another binary format, archive the original first and supply a dedicated decoder. An unsupported table format receives a rejected receipt.
2. For supported complete quote snapshots use [the mapping example](../plans/2.5.0/harness/check_quote_import.py). Pass original bytes and UTF-8 mapping bytes to `import_quotes(root, raw, mapping)`. Specify the exact source, symbol, normalized venue, listing, product model, timestamp unit and decimal shifts. A price scale of 2 converts 9900 to 99. Use JSON Pointer paths for identity, occurrence, source generation, sequence, three clocks and both sides of each level. Do not infer missing quantities or convert bars into executable depth. Keep the receipt with the data. The native catalog still validates rules, the selected source and strategy funding.
3. In **Market data → Imports**, select an entry to see its original columns and coverage. **Mapped** identifies input fields used for conversion. **Retained only** means the original value is available for other analyses. **Unverified** identifies an unsuccessful projection. For research use [the search and read tools](mcp/README.md#find-imported-research-data) or the matching SDK functions. `restore_table(root, receipt_sha256)` reconstructs the table for a mapped import. `read_bytes(root, raw_sha256)` verifies the exact original.
4. **Move to trash** removes a registration from ordinary search and field reads. **Restore** returns it to the library. Both require confirmation and the current revision. Reimporting identical inputs leaves the existing visibility unchanged. No original, other registration, recorded capture, pinned experiment or trading history is deleted. This operation does not free disk space.

General table inspection accepts up to 4 MiB and 4,096 rows. Use the [large Bar file procedure](#large-bar-files) for a longer Bar CSV. Individual preferences for file formats do not affect original retention. The native local catalog still has its own 1 MiB bound. A normalized receipt does not create a strategy, select execution terms or imply a live connection.

## Drive a spot strategy from a separate reference

Use the [interactive example](../plans/2.5.0/harness/check_signal_stream.py) and [tested procedure](TESTING.md#interleaved-signal-stream). This private Replay input supports BACKTEST and PAPER. Supply synthetic books. The strategy generates the orders.

* Use `--stream-local-depth HEADER_SHA256 [CURSOR_SHA256]`. Send the canonical header as one line and the exact prior cursor as the next line only on resume. The header schema is `local-signal-stream/1`. Set `template` to a `local-signal-run/1` request without `rows` or `as_of_ns` in either `signal.reference` or `target`. Set `count` to the total frames, from 1 through 512. The header and event bodies together must fit 1 MiB.
* Specify positive `first_sequence` and `source_generation` separately under `reference_origin` and `target_origin`. For a spot reference also specify its `native` symbol under `reference_origin`. A dated reference uses its own session configuration. Keep target route, units and `local-cash-run/3` funding explicit.
* Each canonical line carries `after_sha256` and `row`. The first predecessor is the header digest. Subsequent lines use the exact preceding cursor digest, excluding the line ending. Set `row.side` to `REFERENCE` or `TARGET` and `row.book` to the corresponding raw book. Send by nondecreasing visibility time. At a tie the earlier line is visible first. Close input after the final line. Save each `local-signal-cursor/1` and its independently retained pin together.
* Read `report.signal` for the observation. Only the first target following new reference data can act on the latest observation. A refusal consumes the opportunity. `processed` counts target books, `submissions` counts new submissions for this frame, and `COMPLETE` means all frames arrived. A missing target has no mark. A stale target with inventory leaves mark, equity and P&L null until a valid quote arrives. Reopening a completed cursor emits nothing.

## Track fees after a strategy trades

For the local [strategy fee examples](TESTING.md#strategy-fee-observations), select `local-covered-program/3` with `reported-ioc/1` and the same warmup and rules as version 2. Feed time-ordered synthetic BOOK, CLOCK and FEE records. The strategy generates its own orders from visible books. An IOC or CANCEL in the input is refused. No live feed, account connection or manual order ticket is needed.

Read `local-covered-program-result/3`. Use each fill's delivery ID for its fee. Supply the exact order, strategy, quote asset, fee ID, amount and predecessor. Use null for the first predecessor. A zero amount confirms a charge of zero and releases its estimate. A correction supplies the new total on that fill. In `fee_states`, `charged` is cumulative for the binding, `count` counts unique changes and `last_applied` is their latest one-based input position. A duplicate leaves all three unchanged. A fee can change balances after STOP while the receipt stays fixed. This does not enable more trading.

## Reading an interrupted experiment

A [publication inspection](TESTING.md#interrupted-publication) gives an economic report at the witnessed input. Compare `observed_through` with `published_through` and `receipt_cursor`. The first can be ahead of both others when a fill or delivery reached the Journal before the Service saved its head. `ABSENT_AT_OBSERVATION` describes the captured snapshot only. Keep the original head, boundaries and independent evidence. Neither outcome enables a retry or grants trading permission.

## Private Journal experiment

Use the [isolated comparison](TESTING.md#dated-service-with-a-private-journal) for a strategy-driven PAPER run with a disposable Journal. Its reviews and heads belong to that database. Keep the verified archive outside the temporary cluster. If startup reports a changed boundary or a Journal mismatch, preserve the files for inspection. Removing the marker or switching to the file-only Service would lose the evidence needed to decide whether a posting already occurred.

## Pause a local PAPER experiment

The [controlled Service example](TESTING.md#controlled-dated-service) runs the same strategy through a real child exit, two Service replacements, delivery and a fresh decision. It is limited to private test builds. Normal installations have no new management command.

After a clean pause, the example accepts clocks for delivery and rejects new books. Each resume needs both synthetic reviews for the current head and generation. Early pause refusals leave the process alive. Allow the first receipt or pending arrival to finish before retrying. A lost running owner cannot resume by adding reviews. STOP blocks all new strategy decisions. A held delivery can post under STOP only if there are no queued arrivals. Preserve all evidence if an owner or boundary is unresolved.

## Use the independent strategy process

On Windows, keep the matching `myrmeon-strategy-worker.exe` next to `myrmeon-replay.exe`. Obtain the expected Worker SHA-256 from a trusted build record. Use `myrmeon-replay --stream-local-worker WORKER_SHA256 HEADER_SHA256 [CURSOR_SHA256]` with the [same program frames](#follow-a-strategy-one-book-at-a-time). Supply lowercase hexadecimal pins. Only the local covered program schemas are supported. The owner starts the child automatically. It accepts neither an executable path in the experiment nor a manual trading instruction.

A missing reply, a changed proposal or an inconsistent acknowledgement stops the stream. Preserve the last complete cursor and its independently retained pin. Start a new pair with that cursor and send only subsequent frames. The [Windows examples](TESTING.md#isolated-program-worker) verify the result against the inline program. This profile has no Service registration, live feed or trading permission.

## Follow a strategy one book at a time

Start with the [entry and exit example](../plans/2.5.0/harness/check_entry_exit.py). The [PowerShell procedure](TESTING.md#incremental-programs-and-listing-calendars) exercises it in both modes using synthetic books. No manual order, live feed or credential is needed.

* For different trading hours in one account use `local-delivery/2`, omit the account calendar and put a complete `calendar` on each listing. Reuse an ID and revision only with identical contents. Each calendar must cover the whole experiment through final delivery. [Three calendars](../plans/2.5.0/harness/check_listing_calendars.py) show a currency posting while shares are still due.
* For a strategy with entry and exit choose `local-covered-program/2`. Supply `warmup_samples` from 1 through 1024 per binding. One or two uniquely named rules can include at most one best-price buy and one best-price sale. The first N books update indicators only. Read `workers[].warmup_remaining` in `local-covered-program-result/2`. The next book can trigger a decision. Two positive opposing intents, even if one would round below a whole share, give `CONFLICTING_INTENTS` and leave the accepted cursor unchanged.
* To use either program version incrementally run `myrmeon-replay --stream-local-depth HEADER_SHA256 [CURSOR_SHA256]`. Use one canonical UTF-8 JSON document per line. Start with `local-covered-stream/1`, a `template` containing the program request without events and a `count` of 1 to 1024. For a restart send the complete independently pinned previous cursor next. Each new frame contains `after_sha256` for the header or latest cursor and one `event` of type BOOK or CLOCK. BOOK sequences start at one independently for each listing. Keep the visible request within 1 MiB.
* Close standard input after the last frame. Save each flushed `local-covered-cursor/1` and retain its digest independently. Hash only canonical document bytes. Reports describe the visible prefix. A final PENDING means obligations or orders remain. A completed cursor emits nothing on repeat. Losing the latest trusted pin prevents a safe continuation. This simulation cannot resume a managed Worker.

## Run one program on several markets

The [example](../plans/2.5.0/harness/check_covered_program.py) supplies historical synthetic books and clocks. The strategy decides whether to buy or sell. No user order, real-time feed, credential or external trading route is required. Use the [PowerShell comparison](TESTING.md#native-programs-and-dated-delivery) to run both PAPER and BACKTEST.

Send a canonical `local-covered-program/1` request using the [funded session framing](#match-a-funded-session). Keep its account, source, calendar and market definitions. Choose `top-ioc/1`, `levels-ioc/1` or [the explicit slippage model](#model-adverse-slippage). Only BOOK and CLOCK inputs are accepted. In `bindings`, specify each unique strategy and listing pair, its base and quote, fast and slow periods, native program, delay_ns and max_order_notional. A binding uses one native rule with NO_ORDER or a best-price BUY_IOC or SELL_ALL_IOC. Use up to 32 bindings and 512 decisions. Program order within a book breaks ties.

The `local-covered-program-result/1` report adds decisions and workers. Match the generated order ID to the order and fill records. QUEUED is initial admission. Read the order for its final outcome. BELOW_STEP and RISK_LIMIT create no order. A worker's accepted_cursor is the last accepted source event index starting at 1, including a no-order decision. Each binding keeps its own sample count. POSITION reflects fills when traded. BASE_FREE and CASH_FREE exclude queued holds and unavailable proceeds. A clock can post both delivery legs without triggering a new decision.

The local BTC/USD comparison uses the same native rule in the immediate Spot simulation. It runs in a separate account. The example combines AAPL, SPY and EUR/USD in the dated account. There is no combined four-market wallet or live feed.

## Review one missing simulator acceptance

In private development, run `myrmeon-replay --review-local-cash BINDING_SHA256` with the same evidence envelope and independent original binding described below. Use this only when one initial acceptance is missing from a retained simulator response. Preserve all later reports, the independent post-acceptance observation, original commitment and original Journal. Never edit an intact capture to fill the gap.

The response uses `local-cash-receipt-review/1`. Check `status` even on exit 0.

- `SETTLED` or `RECEIPTS_PENDING` with `ack_source` equal to `PINNED_JOURNAL` means the recorded acceptance and original simulator commitment matched. Interpret the projection or pending effects as in the strict audit.
- `EXTERNAL_UNATTRIBUTED` means a final outstanding handoff was established without the original acceptance. Leave the exposure unresolved. The reader assigns no strategy, reports no settlement and supplies no receipt tail. Every earlier response must match its original commitment. A different venue, listing, account, timeline or client in the remaining observation causes a refusal even when both copies agree. Preserve the freeze and inspect the original records.

All outcomes require the caller to preserve the freeze. `freeze_required` expresses this requirement. The tool cannot change any account or gate. `send_authority` is always false. Exit 1 refuses the input. For complete evidence use the original audit.

## Audit a retained cash cut

Run `myrmeon-replay --audit-local-cash BINDING_SHA256` with one canonical UTF-8 JSON object on standard input. Only synthetic PAPER and BACKTEST cash runs are eligible. Supply the original lower-case binding from the independent witness. A nearby copy of the digest or a hash of the submitted file cannot establish custody. See [the tested example](TESTING.md#audit-retained-cash-cuts).

Use the `local-cash-evidence/1` schema with the visible `request` of type `local-cash-run/3`, its row count `through`, `epoch` 1, `durable_prefix`, `durable_digest`, the entire ordered `journal` through that event and `placements`. Each placement contains its original `commitment`, approved `order`, ordered `reports` and independently `observed` post-ACK history. The whole document is limited to 16 MiB, the request to 1 MiB. One final LF or CRLF is optional.

Read the `status` in `local-cash-audit/1` even on exit 0. `SETTLED` includes a projection digest for this prefix only. `RECEIPTS_PENDING` gives ordered effect names and a null projection. Preserve all holds. Exit 1 refuses the evidence and exit 2 reports command usage. The command reads no database and issues no orders, writes, continuation or approvals. An earlier valid prefix can pass its own audit. Check the latest head separately and stay stopped if it is uncertain.

## Stream a private ordinary cash run

Use the [stream comparison](TESTING.md#incremental-cash-and-restart) for a runnable example. The same local order simulator can now receive one absolute book at a time. It accepts only an ordinary synthetic cash contract in PAPER or BACKTEST. The caller supplies the total row count before the first book. There is no subscription, external account or execution adapter.

Invoke `myrmeon-replay --stream-local-depth HEADER_SHA256 [CURSOR_SHA256]`. Send canonical UTF-8 JSON records, each terminated with LF or CRLF. Hash the record bytes without the line ending. Retain the header and the last fully verified cursor with their pins outside the reader.

1. Send a `local-cash-stream/1` header with `template`, `count`, `first_sequence` and `source_generation`. The template is the ordinary `local-cash-run/3` request with the `rows` and `as_of_ns` fields omitted. Use one generation and revision. Keep the number of rows times the number of strategies at or below 512.
2. On restart only, send the pinned complete `local-cash-cursor/1` from the previous invocation. A cursor contains the header digest, all visible rows and the verified report. Keep it unchanged even if its status is PREFIX.
3. For each new book send `row` and `after_sha256` in one object. The latter identifies the header for the first row and the preceding cursor thereafter. Read each intermediate cursor before sending more input. Close stdin after sending the final row, **before waiting for COMPLETE**.
4. Require exit 0 for completion. A valid final cursor followed by EOF on a later restart produces no output. Each report counts submissions for its own row. Its input digest covers the canonical batch request through that row with the closing time equal to that row's availability.

Exit 1 means refusal. Exit 2 means invalid command usage. Preserve the last separately verified cursor after a failed or incomplete write. Never infer a fill from truncated output. If the latest cursor or its independent pin is uncertain, keep the simulation stopped. The reader cannot determine that a caller supplied an older valid pair. This bounded command does not implement durable account recovery.

## Check an interrupted archive import

In the private [combined recovery test](TESTING.md#restore-covered-generations-after-database-loss), the original observer must survive database loss. The next importer checks every original generation and the account statement before releasing the first batch. Repeated imports stop at the last confirmed original event. A partial history cannot resume a simulation. If the original archive or observation is unavailable, keep the run stopped. The [test results and limits](../plans/2.5.0/evidence/engine/reentry.md) apply only to the isolated simulation.

## Diagnose an unconfirmed delivery

When a local test stops during delivery, an absent confirmation does not tell you whether the database committed. Compare the original sequence, writer generation and entire account statement, including pending currency pairs and all strategy holds. A second writer must leave earlier events untouched. Missing proof or an unexplained open order means the shared simulation remains stopped.

The [private writer test](TESTING.md#check-covered-writer-turnover) replays an identical Journal append after proving the original database result. It never repeats an order. The [checked scope](../plans/2.5.0/evidence/engine/epochs.md) uses scripted data and isolated processes. It provides no product recovery command or trading permission.

## Check pending shares and currency delivery

In a local covered simulation, a queued order can hold funds before matching. After a fill, keep the outgoing asset reserved until the value date. Incoming shares or currency are unavailable for a second purchase or sale until both legs post. A missing fresh price can still leave the portfolio total unavailable after a successful posting.

The [private replacement check](TESTING.md#rebuild-pending-covered-deliveries) uses a separate temporary database and a surviving witness. If the original input, history, either leg or the confirmed end is missing, leave the run stopped and retain the evidence. Never issue a replacement conversion to make the balances agree. The [experiment](../plans/2.5.0/evidence/engine/dated.md) does not grant trading permissions or restore a product account.

In the controlled registered Service, retry an interrupted publication with the same pinned parent observation and the same destination only if the registered wallet already reserves that exact replacement. The Service verifies the archive, destination and complete wallet history before it finishes the [paused publication](docs/adr/0197-paused-replacement-publication.md). The run retains its holds and needs fresh review before a resume. Without that reservation, keep the incomplete destination for inspection and use a fresh empty one with the original proof of the pause. Never infer missing events or balances.

## Check recovery of an interrupted simulation

Use the [guarded comparison procedure](TESTING.md#reconstruct-committed-local-cash) only in a private development checkout. It handles local version 3 cash experiments and the single-signal example with simulated funds. The database remains a disposable test fixture. A missing ordinary CLI result cannot be recovered by pointing the Replay command at a database.

Keep the original input, committed event evidence and ordered native replies together. A proposed receipt tail is a diagnostic result. Only the isolated test owner can append the verified outstanding receipt effects in these checks. A new read must confirm completion. If any witness is missing, preserve the hold and investigate. Do not replace an original commitment with a hash from the interrupted process, resubmit an order or infer permission to trade from a reconstructed result.

## Use an independent target

Run the [AAPL to BTC/USD example](../plans/2.5.0/harness/check_signal_target.py) in a private checkout. This uses one synthetic clock, one opportunity and no external gateway. Use the executable named `reviewed.exe` for this batch.

```powershell
$py = '..\testpy\Scripts\python.exe'
$probe = 'plans/2.5.0/harness/check_signal_target.py'
$exe = 'plans/2.5.0/work/r4-signal/reviewed.exe'
& $py -X utf8 -B $probe --example PAPER
& $py -X utf8 -B $probe --example BACKTEST
& $py -X utf8 -B $probe $exe
```

1. For observation alone, pass the signal object from the example to `--inspect-local-depth SHA256`. Send only canonical compact UTF-8 JSON with sorted keys and no trailing newline. Hash the exact bytes. Declare base, quote and EMA periods 2 and 4. The one allowed rule compares the fast EMA to the slow EMA using GT. Only its predicate is evaluated. A null match means no current comparison.
2. For simulation, use the entire `local-signal-run/1` request including the explicit execution identity and a funded `local-cash-run/3` target. Its single strategy must carry the same program. The first target availability must equal the observation cutoff. Only that row can trigger an IOC. A rejection consumes the opportunity. Later rows can still change the mark.
3. Use the simulation and continuation commands [below](#match-a-funded-session) with canonical request and report lines. Count target rows only. With empty target rows omit COUNT and prior. Check MISSING separately from COMPLETE. A valid empty tape reports the signal, cash and zero trades. It accepts no continuation. A fresh experiment needs its own pin.

Use version 3 for new private ordinary cash runs. Versions 1 and 2 remain readable with their historical predecessor behavior. A rejection followed by an accepted empty decision can cause a spurious later refusal in those versions. Never change the version on a prior report. See [the measured example](../plans/2.5.0/evidence/engine/signal.md).

## Confirm or correct a fee after execution

Select `reported-ioc/1` in the [funded session](#match-a-funded-session) with the same depth and fee rules as [multi-level matching](#match-several-prices-on-one-order). Run the supplied local examples from the checkout root with the pinned private Replay build. Each printed request includes its synthetic account and full event schedule.

```powershell
$py = '..\testpy\Scripts\python.exe'
$probe = 'plans/2.5.0/harness/check_reported_session.py'
$new = 'plans/2.5.0/work/r4-reported/myrmeon-replay.exe'
$old = 'plans/2.5.0/work/r4-levels/myrmeon-replay.exe'
& $py -X utf8 -B $probe --example PAPER
& $py -X utf8 -B $probe --example BACKTEST
& $py -X utf8 -B $probe $new $old
if ($LASTEXITCODE -ne 0) { throw 'Reported fee check failed' }
```

Each FEE event supplies `at_ns`, a native `id`, the original `order`, `strategy`, mode-specific `delivery`, quote `asset`, canonical decimal string `amount` and `prior`. Use null for a first report. For a correction supply the latest report ID for that execution and the full new fee. A positive amount charges cash and a negative amount credits a rebate. Never enter the difference as the replacement. The [generator](../plans/2.5.0/harness/check_reported_session.py) derives the delivery ID from the same account, order ID and zero-based execution number.

The fill's `fee` is zero because delivery exchanges principal. Read `expected_fee` and the order's `fee_state` array for each estimate, actual hold, latest confirmed amount, report ID and signed remaining entry fee. A missing confirmation is null even for a zero estimate. Subtract `realized_entry_fee` from a sale's `realized_pnl` for its fully attributed result. Do not subtract those fees from the portfolio again.

An unresolved fee or debt keeps the last report PENDING. A shortfall freezes the shared wallet in this simulation. FROZEN orders will never retry automatically. Check the original report and correction sequence before running another experiment. See [fee diagnostics](TROUBLESHOOTING.md#an-order-is-frozen-or-a-reported-session-stays-pending) and [the exact comparison](../plans/2.5.0/evidence/engine/reported.md).

## Model adverse slippage

For a local funded session or a direct `local-covered-program/1` or `local-covered-program/2` experiment, replace the `model` value with the following object. Leave the strategy, limit, delay, fee schedule and BOOK events unchanged.

```json
{"schema":"levels-ioc/2","slippage_ticks":1}
```

The tick count must be an integer from 0 through 4294967295. Use 0 for a comparison without added cost. A buy at a displayed 44.00 with a 0.01 tick costs 44.01 at one tick. A sale at 44.00 receives 43.99 before fees. A 44.00 limit blocks either of those examples. A partially executable ladder stops at the first unavailable price.

The fill reports `displayed_price`, `slippage_ticks` and the actual `price` used for delivery and fees. The order only removes volume from the displayed level. Changing the count requires a new request digest and a fresh experiment. The earlier string models still work unchanged. Use their original values to reproduce older reports. Registered dataset profiles and programs using delayed fee reports keep their existing model requirements.

## Match several prices on one order

Select `levels-ioc/1` in the [funded session](#match-a-funded-session) request. Use a private local build that supports this model and only synthetic BACKTEST or PAPER data. The older single-price model remains available. To reproduce both settings from the working tree, use the [sample generator and comparison](../plans/2.5.0/harness/check_levels_session.py).

```powershell
$py = '..\testpy\Scripts\python.exe'
$probe = 'plans/2.5.0/harness/check_levels_session.py'
$new = 'plans/2.5.0/work/r4-levels/myrmeon-replay.exe'
$old = 'plans/2.5.0/work/r4-fills/controlled-02/myrmeon-replay.exe'
& $py -X utf8 -B $probe --example PAPER
& $py -X utf8 -B $probe --example BACKTEST
& $py -X utf8 -B $probe $new $old
```

Supply one to eight prices on each side, best first. A repeated snapshot does not undo consumption. A delayed order reserves its original maximum spend even when only one level is currently displayed. Choose ORDER for a fixed charge or minimum applied to the whole order, or FILL for a charge applied separately at each price. Every fee in this example is confirmed in quote currency at execution. Delivery may occur later.

Check `orders[].executions` for the ordered delivery IDs. The singular `execution` is null unless there was exactly one fill. Each fill links the order, native trade and delivery. The `fee_order` field records the admitted policy and its facts, or null when no fee order was bound. The three-market example ends with 10 fills and 414.57684997 USD of simulated value. An old build refuses this model. Start an independent request when changing the model. Never relabel a previous result.

The 1,024 input limit does not guarantee that all executions fit. Keep at most 4,095 combined execution and clock facts before the final delivery cut. Count one execution per filled price. The [separate byte and result constraints](#match-a-funded-session) still apply. See [the detailed example](../plans/2.5.0/evidence/engine/levels.md).

## Match a funded session

Use only synthetic data. Print either [example](../plans/2.5.0/harness/check_covered_session.py) or run both modes against the retained private executable from the checkout root.

```powershell
$py = '..\testpy\Scripts\python.exe'
$probe = 'plans/2.5.0/harness/check_covered_session.py'
$exe = 'plans/2.5.0/work/r4-matching/myrmeon-replay.exe'
& $py -X utf8 -B $probe --example PAPER
& $py -X utf8 -B $probe --example BACKTEST
& $py -X utf8 -B $probe $exe
```

Use `local-covered-session/1` with model `top-ioc/1`, a fully allocated covered account and a local simulation source. Provide 1–1,024 ordered BOOK, IOC, CANCEL or CLOCK events. A CLOCK advances the experiment through arrivals and value dates. Each listing has its own sequence, one bid and one ask. An order can take at most one level. Its delay is in nanoseconds. Incoming assets remain unavailable until delivery.

For `--simulate-local-depth SHA256 [COUNT]`, send one compact, sorted UTF-8 JSON line without extra spaces. Hash that line excluding the terminator. COUNT includes all event types. For `--resume-local-depth SHA256 PRIOR_SHA256 [COUNT]`, send the same input followed by the previous canonical result on its own line. Preserve both trusted pins. The limits are 1 MiB for input and 16 MiB for the result. The reader reconstructs the previous prefix before applying more events.

PREFIX means there are more input events. PENDING means the input ended with queued orders or undelivered obligations. COMPLETE means all events ran and no such obligations remain. Check the portfolio separately. Missing valid bids leave the total null. See the [measured balances](../plans/2.5.0/evidence/engine/matching.md).

## Observe a dated market without an account

From the private checkout root, print the [synthetic AAPL request](../plans/2.5.0/harness/check_session_observation.py) or test it against the retained Replay binary.

```powershell
$py = '..\testpy\Scripts\python.exe'
$probe = 'plans/2.5.0/harness/check_session_observation.py'
$exe = 'plans/2.5.0/work/r4-session/myrmeon-replay.exe'
& $py -X utf8 -B $probe --example
& $py -X utf8 -B $probe $exe
```

The existing `--inspect-local-depth SHA256` command accepts the new local-session-inspection/1 request on stdin. The pin must cover every input byte including any line ending. The probe hashes and sends the same bytes directly. The maximum input size is 1 MiB. Use only a synthetic calendar, listing, named reference source, bid observation program, visible rows and a cutoff. Supplying an account, trading mode or approval causes refusal.

The fixed example uses eight-decimal arithmetic on the highest bid. Each moving average starts at zero. On each accepted observation, add the difference between the bid and the previous average divided by its period, truncating toward zero. UP, DOWN and FLAT compare the fast and slow values. They describe this calculation only. No trading action is requested. Historical observations remain visible through a closure. A current comparison requires FRESH.

| Status | Meaning |
|---|---|
| FRESH | The latest book belongs to the eligible period and is within the inclusive source age limit. |
| MISSING | The session expects data but no book has been supplied. |
| STALE | The latest eligible book is past its original deadline. |
| HALTED | A known halt is in effect. |
| CLOSED | The calendar or extended-hours policy disallows this session. |
| REOPEN_REQUIRED | Supply a new eligible book after reopening or resumption. A pre-halt or previous-session book cannot supply a current signal. |

The program, calendar, listing and input have separate digests. A field-level refusal has no output report. The observation path exposes only OBSERVE. Neither its input nor its output can be used as a simulation request. See [measured scope](../plans/2.5.0/evidence/engine/observation.md).

## Reproduce the earlier spot extension

Use the [frozen local contract](docs/adr/0092-bounded-local-cash-extension.md) when an adapter supplies absolute books and settlement is immediate in quote with basis-point fees. The commands below run in the private repository root. They need no account, network or database. The private executable is a retained test build.

```powershell
$py = '..\testpy\Scripts\python.exe'
$example = 'plans/2.5.0/harness/check_cash_extension.py'
$exe = 'plans/2.5.0/work/wave0-r4/controlled-07/myrmeon-replay.exe'
& $py -X utf8 -B $example --example OBSERVE
& $py -X utf8 -B $example --example PAPER
& $py -X utf8 -B $example --example BACKTEST
& $py -X utf8 -B $example $exe
```

1. Start with the [example](../plans/2.5.0/harness/check_cash_extension.py). Give the venue and instrument stable IDs. Keep the native code, provider alias and economic assets separate. The example adds a third venue where the code BTC-USD names RED/BLUE. It sets a tick of 0.25, step and minimum of 0.1 and a 25 bps fee in BLUE.
2. Bind the same listing to the source and supply exact strings for prices and sizes. Inspect the observation first. Check the returned terms, rules digest and effective operations. A reference grant returns OBSERVE and REFERENCE_ONLY. It cannot authorize simulation.
3. For a separate local simulation, use the simulation binding with PAPER or BACKTEST. Keep the program and budget stable when comparing definitions. Supply one complete finite tape and one effective revision. Books at later times still need valid prices and quantities.
4. For a direct call, hash the exact UTF-8 JSON line without the line terminator. Send it on stdin to `myrmeon-replay --simulate-local-depth SHA256 [COUNT]`. COUNT is the cumulative number of rows. Preserve the exact result and its separately trusted digest. Use `--resume-local-depth SHA256 PRIOR_SHA256 [COUNT]` with the original request and result on separate lines. The harness writes bytes directly to avoid shell transcoding.

The unchanged example must produce cash 1619.8995 BLUE, fees 0.3005 BLUE and P&L 0.6995 BLUE in both modes. Repeating the final prefix submits zero orders. Missing reports, new input bytes or an unsupported model require investigation. Do not repair a continuation by replacing its trusted pin. An identical schedule does not identify the full dataset. [Verification and limits](../plans/2.5.0/evidence/engine/fresh.md) cover historical compatibility and the separate recovery fixture.
