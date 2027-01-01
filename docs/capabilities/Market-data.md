# Market and recorded data

## Read market status in the local candidate

Open **Data sources** for the account, reader, instrument and channel. The reader's last activity can come from another instrument. Each binding shows its own reception time, age and gaps. A complete quote or book observed in the last five seconds is local evidence of reception. The venue may have changed since then. A trade by itself, missing binding evidence, a future time or a gap cannot establish a current quote. The Markets overview does not require an instrument.

Under **Settings → Network**, **Test Binance Spot** checks only the public BTCUSDT bid and ask on the effective route when clicked. It cannot verify credentials, trading permissions or other feeds. Under **Settings → About**, compare the running version, verified installation selection and short desktop and manifest digests. Standalone builds have no selected installation. A pending switch leaves the selection unverified. The installed ZIP digest requires matching installation history. The manifest identifier is distinct from a ZIP digest.

## Observe and record a public feed

1. Open **Market data → Markets**. Review support and current conditions. Select an instrument in Data sources when recording.
2. Open **Data sources**. Select the instrument, channels and depth, then **Start recording**. The recorder connects on demand.
3. Check the last valid event and gaps. **Stop recording** releases the recorder. Other consumers remain independent. Existing desktop observations retain a stop control.
4. In **Data library**, search by symbol or source and filter to captures or imports. Review the recorded interval and continuity. Follow the instrument link to check engine readiness. For a finished public recording, expand its instrument and choose **Move to Trash**. It continues to use disk space. Set Source to **Trash** to restore it or explicitly confirm **Delete permanently**. Permanent deletion removes the selected archived events and their local metadata. Copies and independently registered imports are unaffected. Any saved reference that needs those bytes may become unusable. Active recordings, historical Reader sessions and trading journals cannot be removed with this action. Imported datasets retain their separate trash and restore workflow.

Matching public consumers can share one upstream connection. Detaching a consumer preserves the other subscriptions. Standalone public observation does not need a Paper lane or a funded account. A strategy's execution book is a separate source.

## Bring data from an API

A skill or local program can fetch data from an authorized provider. Keep authentication in the calling program. Export UTF-8 CSV or JSON Lines with the provider, symbol, price units, timestamp unit and clock convention documented. For instance, a quote export can contain the following original columns.

```csv
symbol,observed_ms,bid,ask,bid_size,ask_size
BTCUSDT,1735689600000,94000.10,94000.20,0.4,0.3
```

This is a raw sample. Specify the field mapping, venue and time semantics before use. Preserve the bytes through the local catalog and use the receipt for [inspection, mapping, validation and registration](../../mcp/README.md#register-a-local-research-dataset). Look up the registered revision under **Data library → Imports**. An inspected sample alone provides no reusable dataset. A table can remain useful for field research without meeting a backtest's requirements. A custom streaming endpoint requires an adapter.

## Read authorized sources

Use `list_market_sources {}` with a `data` grant. Start with the returned source adapters, exact field/channel descriptors and venue-specific scope. `get_market_snapshot {"alias":"spot-book"}` reads the connected Service's authorized Reader facts. It returns only visible observations and their quality. Use `myrmeon-reader --market-catalog` for the compiled wire registry. [Capabilities](../../CAPABILITIES.md) · [Command schemas](../command-reference.md)

## Research without an installed strategy

Reuse an existing authorized Reader when it covers the same venue, product, instrument and channels. For a managed Paper Service, `get_market_snapshot {"instrument":"BTCUSDT"}` can inspect the current execution book without creating a strategy alias. If no matching Reader is running, an authorized local Agent can prepare and start a Paper lane for the public source and leave it without an installed Worker. This route needs the local Paper Service, Journal and isolated account configuration. The MCP data grant provides reading access. Starting a Reader still uses the local lane CLI. [Public and offline Reader endpoints](../lane-operations.md#public-and-offline-reader-endpoints)

Call `list_market_captures {"instrument":"BTCUSDT"}` to see existing captures under the configured DataRoot. Multiple research clients can read the same capture. `read_market_capture` accepts the returned `key` and optional `channel`, `start_ns`, `end_ns` and `limit`. It verifies the finalized Raw archive and returns a bounded preview in venue occurrence time. Look at `preview_truncated`, the source continuity and the capture's recorded channel. Aggregate `TRADE` and `INDIVIDUAL_TRADE` can describe the same trades. Reuse only one of them for flow totals. For paginated available-time history use a registered normalized dataset. [Historical catalogues](../../mcp/README.md)

In desktop capture history, open **Candlesticks** and choose **Chart channel**. **Auto** prefers `INDIVIDUAL_TRADE` when recorded and otherwise uses `TRADE` when available. **Chart source** identifies the recorded channel. An explicit choice stays in effect across interval changes for that capture. Selecting an absent feed gives `NO_TRADE_CHANNEL`. The records preview still shows all channels.

Capture and report charts use elapsed UTC time. Hover a bar to read its opening time. **Time without bars** counts blank time on the plotted axis. At one-minute resolution, trades at 10:00 and 11:00 with no trades between them leave 59 blank minutes. **Source gaps** highlights only reported interruptions on the occurrence clock. Its shaded intervals can overlap blank time or partial trading activity. Empty buckets alone do not establish feed loss.

An active capture exposes progress and its connected Paper Service exposes the current book. Use `read_recent_market` with the capture `key`, an optional exact `channel` and a window in local event availability time. Set `lookback_ns` or an explicit `start_ns` and `end_ns`. To page, hold the window fixed and pass `next_after_raw_seq` as `after_raw_seq`. The response gives the observed time range, index and data age, source sequence in each row, gap notices and truncation reasons. Live frames are checked within the indexed written boundary. The whole archive receives its independent verification when finalized. The live read has a bounded recent index and compressed/decoded byte budgets. Choose a smaller window or use finalized history when coverage is insufficient.

Public Reader capture access applies independently of whether the lane is Paper or Live. Reuse the active Live market's public capture when it is within the authorized local DataRoot. The market read does not require private venue credentials. Live account reads and durable performance projections retain their local authorized paths. `get_market_snapshot` is scoped to managed Paper. [Operating modes](Modes-and-operations.md) · [Live account reads](../credentials.md)

| Wire adapter | Data and bindings | Conditions and limits |
| --- | --- | --- |
| `binance-spot-controlled` → `binance-spot`, `SPOT`, `binance-spot-wire/1` | `BOOK_SNAPSHOT`/`BOOK_DELTA` (`spot-book-snapshot`/`spot-book`), aggregate `TRADE` (`spot-trade`), individual `INDIVIDUAL_TRADE`, and `QUOTE` (`spot-quote`). | Local wire fixtures and configured public WS + REST, with declared read scope and instrument. Default trade source is `<symbol>@aggTrade`. Subscribe explicitly to `<lowercase-symbol>@trade` and allow `INDIVIDUAL_TRADE` to use `spot-individual-trade`. Both streams can describe the same executions. |
| `binance-usdm-perp-controlled` → `binance-usdm`, `PERP`, `binance-usdm-perp-wire/1` | Snapshot, delta, aggregate trade, quote, `PERP_MARK`, `PERP_INDEX` and `PERP_FUNDING` under `perp-*` aliases. | Historical catalog aliases need the actual venue IDs from their recorded bindings. Native `PERP_OPEN_INTEREST` is typed historically and has no registered public Reader subscription. Funding observations carry a rate, not cash settlement. |
| `polymarket` → `PREDICTION_CLAIM`, `polymarket-market/1` | Outcome-specific snapshots, deltas, trade and quote. `discover_polymarket_markets`, `read_polymarket_book` and `read_polymarket_trades` are independent public queries. | Market version, exact instrument, outcome and native token/position ID matter. Discover with `{"limit":20,"closed":false}`, follow cursor and pass a discovered market ID/outcome to book or condition ID to trades. Gamma/CLOB/Data access and pagination are external. [Polymarket](../../mcp/POLYMARKET.md) |

## Reader and data semantics

The bundled Reader template shows Binance Spot public market data, without a private API key. Use `--config FILE` and the operator's connected local Service, boot context, IPC token, instrument and matching data lane grant. `feed_mode` defaults to `auto`. `legacy` selects simple book rows, and `wire` uses an explicit `wire_protocol`, with `wire_public_ws` and optional `wire_rest_base`, an explicitly configured public JSONL TCP peer, a loopback peer or a file source. `interval_ms` is required and nonnegative. `limit` defaults to 0, processing until the selected source ends or the session stops. `loop` defaults false. `max_reconnects` counts retries after the initial connection. A persistent `wire_public_ws` set to `OFFICIAL` or `wss://ws-subscriptions-clob.polymarket.com/ws/market` retries continuously by default. Other URLs, TCP relays, loopback and timed captures default to three retries. Explicit values override both defaults. Zero permits one initial attempt, one permits two total attempts, and three permits four. The ongoing value is 4294967295. An explicit Binance URL follows the finite default even when the host is an exchange host. The ready file and final Reader report expose `retry_policy` with origin, mode and limit. Managed read-only outcomes use one outer budget for both legs. The separate interval-series book runner retains ongoing retry until its deadline unless `max_reconnects` is specified. `publish_depth` defaults to 5 and accepts 1–20 visible levels; it remains the compact cut width and is independent of the internal reconstruction depth. `snapshot_depth` is the initial REST depth maintained inside the Reader: 5000 for Binance Spot and 1000 for USD-M Perp by default. It accepts only documented Binance REST depth limits for the selected protocol and is rejected rather than clamped for any other value. The internal depth does not enlarge IPC frames or the published cut. `source_generation` and `start_sequence` default to 1. `market_policy.cut_deadline_ns` uses a 5 s default and integer nanoseconds. `raw_queue` defaults to 1024 as compatibility configuration. The independent Raw FIFO is bounded by outstanding records and charged bytes. A capacity rejection records the missing suffix. Use the configured readiness and archive reports. A network query alone does not establish a healthy strategy input.

A Reader ready file confirms process readiness. Use `execution_ok`, `data_ready` and `dataset_quality` from the terminal capture or quality report separately. A verified empty archive can have a successful process exit and no usable observations. A qualifying event is a complete normalized record or a legacy cut. `RETRY_EXHAUSTED`, `SOURCE_GAPS` and `NO_MARKET_EVENTS` prevent complete dataset status. Capture counts under `RECEIVED` are provisional. Final `RAW_READBACK` counts include archived recovery snapshots, exclude raw wire and maintenance records, and retain gap events. A completed snapshot never erases a past gap. History and projection check complete Zstandard frames, recorded byte count when present, session sequence, digest and totals. Inspect `missing_archive_evidence` for legacy omissions. A damaged tail reports the number of complete lines in earlier completed frames for diagnosis. The failed scan yields no verified dataset.

Desktop, MCP and storage usage read the same configured Raw paths. An explicit `MYRMEON_UI_CAPTURE_ROOTS` path list replaces discovery defaults. Otherwise, combine `storage.json`'s `roots.raw`, optional top-level `capture_roots` array of absolute directories, `DataRoot/raw`, immediate legacy lane Raw directories, and Raw directories in the lane selected by `Use-Myrmeon.ps1 -Lane`. Nested paths count once. With no configured Raw directory, the catalog retains its bounded DataRoot fallback. The discovery list does not add retention targets. Storage usage aggregates the listed directories. Free space and retention still refer to the configured primary storage root.

On the real Binance public WebSocket + REST path the Reader also performs non-blocking proactive depth maintenance. `active_refresh` defaults true there; `refresh_low_watermark_factor` defaults 2 (the watermark is twice `publish_depth`), `refresh_sustain_ms` 1000, `refresh_cooldown_ms` 30000, `refresh_max_backoff_ms` 120000, `refresh_poll_ms` 100, `refresh_history` 4096 and `refresh_timeout_ms` 5000. One REST snapshot fetch may be in flight at a time; it runs on a detached HTTP client while WebSocket frames, book application and compact publication continue. The candidate snapshot is bridged against bounded raw deltas using the protocol's documented Spot `U/u` and USD-M `U/u/pu` rules and replaces the authority only when its sequence boundary equals the live bridge boundary and its visible compact cut agrees with the authoritative cut. A gap, reconnect/generation change, malformed/overflowing history, timeout, rate limit or visible mismatch discards the candidate without publishing synthetic deltas or gaps. Rate limits honour the response status and `Retry-After`; failures use bounded exponential backoff. The Reader report distinguishes requested `snapshot_depth`, actual received snapshot level counts, internal certified depth, compact `publish_depth`, the refresh low watermark and each binding's declared `required_depth`. The Raw archive records a real `myrmeon-raw-depth-refresh/1` maintenance row for each takeover (snapshot update id, digest, REST snapshot receipt time, the actual takeover-visible time in the market-event clock, source generation, Reader source-sequence boundary, certified bid/ask depth, price-range coverage and the exact certified ladder levels). Normalized Parquet carries this maintenance row in file metadata. Replay applies the takeover state at that visible time, before any later event, without emitting a market event, cut or strategy decision; it never applies the takeover earlier than the Reader made it visible. Failure to archive the row follows the existing Raw archive quality contract and is reported as an incomplete Raw archive, never silently reconstructed from later depth.

Each binding declares `alias`, `venue`, `product`, `instrument`, `channel`, `schema_version`, `required_fields`, `required_depth`, `freshness_ns` and `authorized_scope`. Match aliases exactly even when they represent adjacent snapshot and delta channels. Time fields distinguish venue occurrence, local receipt, strategy availability and logical timeline. Study windows use inclusive availability times in Unix ns. An unknown historical clock remains unknown. Delay uses the chosen time axis. Price, quantity and rate units correspond to the exact venue and instrument. Values are stored as eight-decimal fixed-point throughout the native kernel; see [research parameters](../research-parameters.md#fixed-point-precision) for precision limits, and each instrument's tick, step and minimum size for valid values. `mid=(bid+ask)/2`, `spread=ask-bid`, cumulative sizes and `imbalance=(bidQty-askQty)/(bidQty+askQty)` depend on the exact reconstructed book and chosen depth. Sparse depth arrays encode only changed levels. Nonpositive denominators, shallow books and missing fields are reported through calculation and coverage state instead of invented values.

Snapshot baseline, continuity, native occurrence identities, generation and sequence matter. A clean resnapshot establishes the current book. Retain the recorded gap across the missing interval. Old `TRADE` rows can have unspecified granularity. Bind `aggregate_trade_qty` when proving aggregation matters.

## Register, acquire, inspect and replay history

Set `MYRMEON_MCP_RESEARCH_CATALOG` to an operator-owned `myrmeon-research-catalog/1` JSON file with `datasets` and `targets`. The product CLI installs a complete synthetic example beside the supplied initial catalog. [Research sample](../lane-operations.md#research-sample) For datasets, provide `id`, label, source binding, a `feed` with format, provenance and rules version, and local `path`. Paths are relative to the catalog or absolute. Target entries define exact execution scope/account domain, quote/base, balances/allocation, fee, risk and simulation policy. Use one registered dataset for every declared strategy input alias.

| Format | Input and interpretation |
| --- | --- |
| `SYNTHETIC_SPOT_BOOK_JSONL` | Controlled snapshots with `bids`/`asks` as `{"price":"100","qty":"1"}` rows, `ts_ns`, and optional `last_price`. Suitable for small controlled studies. |
| `SYNTHETIC_SPOT_OBSERVATION_JSONL` | Controlled typed `OBSERVATION` rows with close/volume support. The source binding governs accepted fields. |
| `B13_BINANCE_BOOK_DATASET` | B13 book and timing identity. Pin declared instrument/origin when available. Recorded price and quantity grid and product identities apply. |
| `B13_FUNDING_OBSERVATION_JSONL` | Historical funding observations. A rate and its available time remain distinct from account settlement. |
| `NORMALIZED_MARKET_EVENT_JSONL` | Native typed events. Keep the original digests, clocks, provenance, authorized binding and continuous preceding snapshot/deltas. Unchanged observations and unknown clock fields retain their meaning. |
| `NORMALIZED_MARKET_EVENT_PARQUET` | Native Replay and registered MCP history also accept sealed, normalized, single-binding Parquet, even if this storage variant is absent from the base historical discovery list. Register `sha256`. Supply the native schema and attestation. |

For remote input, substitute `download: {"url":"https://example.com/closed-market-file","size_bytes":123,"sha256":"<lowercase 64-hex digest>"}` with operator-verified URL, exact positive byte count and SHA. The operator registers each URL. Download uses HTTPS without URI credentials or redirects, 20 s request timeout and exact size+digest verification before atomic publication into that principal's cache. Inspect `list_datasets`, then call `prepare_backtest_data {"dataset_ids":["selected-id"]}` with `research` and `data`. States include `DOWNLOAD_AVAILABLE`, `DOWNLOADED_AND_VERIFIED`, `VERIFIED_CACHE`, `LOCAL_AVAILABLE` and `LOCAL_SNAPSHOT`. A missing cache, invalid hash, network/size error or unavailable source prevents use. It does not create fictitious data; temporary download files are cleaned. Plan disk space before downloads. The package provides catalog-based downloading and does not provision a central vendor or automatically fetch all missing history.

Call `get_dataset_quality {"dataset_id":"selected-id"}`, then `read_market_history {"dataset_id":"selected-id","start_ns":1700000000000000000,"end_ns":1700000001000000000,"offset":0,"limit":100}`. The history accepts optional pin `expected_sha256` and pages up to 100 rows. Read available bounds, source identity, continuity, gaps/depth, unknowns and `next_offset`. Native quality checks can refuse a run. Explicitly accepted issue codes and a reason remain linked to any partial result. A catalog entry, acquisition time or `COMPLETE` task alone does not establish full continuous coverage.

## Raw retention and closed archive conversion

The Reader writes separate checksummed `raw-market-*.jsonl.zst` streams on its asynchronous market archive path. At orderly session completion `finish` drains, closes and reads back the file. The final report distinguishes completeness, gaps and failures. Use the exact file and Reader archive attestation `{"schema":"myrmeon-dataset-archive-quality/1","dataset_sha256":"…","archive":{…}}` through `archive_quality_file` as applicable. Legacy JSONL remains readable. Raw market archive compression is distinct from process stdout, application logs, economic Journal and Worker state. No generic automatic log compression ships.

The following example projects a closed Reader archive to its Binance Spot individual-trade binding. Set `$archivePath` to the Raw file and `$outputPath` to a new Parquet file. Use `$myrProgram` and `$myrPython` from the [installation guide](../../INSTALL.md). The example reads the recorded binding, provenance and rules version from the first matching event. For a different binding, adjust the channel selector.

```powershell
$tradeEventJson = @'
import io, json, sys
import zstandard

with open(sys.argv[1], "rb") as raw:
    stream = zstandard.ZstdDecompressor().stream_reader(raw) if sys.argv[1].endswith(".zst") else raw
    with io.TextIOWrapper(stream, encoding="utf-8") as records:
        for line in records:
            if not line.strip():
                continue
            record = json.loads(line)
            if record.get("schema") == "myrmeon-raw-market-event/1":
                event = record["event"]
                if event["binding"]["channel"] == "INDIVIDUAL_TRADE":
                    print(json.dumps(event))
                    break
        else:
            sys.exit("INDIVIDUAL_TRADE not found in this archive")
'@ | & $myrPython - $archivePath
if ($LASTEXITCODE) { throw 'Could not read the recorded trade binding' }
$tradeEvent = $tradeEventJson | ConvertFrom-Json

$request = @{
    action = 'normalize_parquet'
    feed = @{
        binding = $tradeEvent.binding
        path = $archivePath
        format = 'NORMALIZED_MARKET_EVENT_JSONL'
        provenance = $tradeEvent.provenance
        rules_version = $tradeEvent.rules_version
    }
    reader_archive = $true
    output = $outputPath
}
$request | ConvertTo-Json -Depth 12 -Compress | & "$myrProgram/bin/myrmeon-replay.exe" --research
if ($LASTEXITCODE) { throw 'Archive conversion failed' }

$history = @{
    action = 'history'
    feed = $request.feed.Clone()
    offset = 0
    limit = 100
}
$history.feed.path = $outputPath
$history.feed.format = 'NORMALIZED_MARKET_EVENT_PARQUET'
$history | ConvertTo-Json -Depth 12 -Compress | & "$myrProgram/bin/myrmeon-replay.exe" --research
if ($LASTEXITCODE) { throw 'History inspection failed' }
```

Omit `reader_archive` for exact event JSONL. Conversion preserves the original producer sequence, occurrence ID, fixed-point values and clocks. It counts exact duplicates and rejects conflicting same-identity rows. Verify the new file and register it separately from the Raw capture.

History reports a proven channel projection when intervening original records account for every skipped producer position within one generation. Omitted book changes still require a contiguous recorded book before deltas can be used. Gaps without projection evidence, including legacy Parquet jumps, report `PRODUCER_CONTINUITY_UNCONFIRMED`. Binance Spot individual trades also report `NATIVE_TRADE_ID_GAP` and the missing ID interval when adjacent retained trades skip IDs. A complete report describes the observed segment and its internal continuity. Use the closed Raw archive's attestation and coverage separately to establish elapsed capture coverage and segment boundaries.

Storage root usage and explicit retention of retired archive files are documented in [Modes and operations](Modes-and-operations.md). Public Binance/Paper data and Raw behavior have controlled or limited evidence. Current external access depends on network and venue.
