# Operate a Myrmeon lane

Use [public series](interval-series.md) for unprivileged Shadow and isolated Paper. A [fixed-clock plan](interval.md) cannot grant sending authority. A controlled or Live lane requires its own Service, explicit approval, pinned bindings and recovery checks.

This release requires a [fresh account profile and empty Journal](live-account-upgrades.md). Before reinitializing, stop previous writers and verify actual exchange balances, obligations, orders and positions. Preserve the previous files offline. Review [execution protection](execution-protection.md) for position limits, account observations and STOP reporting.

Complete [installation](../INSTALL.md) once. Use the same private Windows profile when preparing, inspecting or running a lane. In each operator terminal set the verified installation path, external configuration and data paths, and dedicated CPython environment from the installation guide.

For personal contracts use [Manual Live](manual-live.md) in the standard desktop. Agent Live order requests use `propose_contract` and require your confirmation. Do not pass a personal control file to the Agent host. A separate Windows profile is optional.

## First Polymarket connection

The desktop and operator CLI use the same native one-order request, confirmation and receipt store. Register the account privately. Check current inventory, working orders, unresolved submissions and settlement obligations before opening an account. A new service cannot adopt an old ledger.

The following schematic draft is for the operator CLI. Use the original public Gamma market object, decimal token ID, verified tick and fee ceiling, decimal strings for amounts and an explicit expiry with offset. For Agent proposals use the [versioned envelope](manual-live.md#contract-interface).

```json
{
  "kind": "SINGLE_EXECUTION",
  "execution_id": "<stable ID for this order>",
  "market": {},
  "asset_id": "<decimal token ID>",
  "outcome": "<exact outcome>",
  "tick_size": "<tick>",
  "fee_upper_bps": 1000,
  "capital": "10",
  "max_order": "5",
  "expires_at": "<ISO 8601 with offset>",
  "order": {"side": "BUY", "order_type": "FAK", "price": "0.50", "total_pusd": "5"}
}
```

For an immediate buy, choose FAK or FOK and provide the total pUSD budget including fees. A ticket's expiry blocks new submissions. Existing orders, positions and settlement obligations remain with the account.

Use the installed Python environment and matching native binaries. Configure the operator's private Journal in `<ConfigRoot>/pg.json`. The following command requests a review. Supply `--account` with the exact ID if several accounts match.

```powershell
& $myrPython $myr live-connect --config-root $myrConfig --input $intent --language en --start
```

Read the `REVIEW_REQUIRED` summary. Check the account, market, outcome, exact order, cost ceiling, fees and expiry. When the account is new, the first confirmation enables only the account. Review the order separately using the same draft. A market registration may also require a separate check before order review.

Only the trusted local operator can confirm the exact pending review. Use the same input, account and `--start` with `--confirm` and its `review_sha256`, or choose the local `--window` prompt. Never pass a digest, control file or credential to an Agent. The native `PREVIEW` and `SUBMIT` flow permits one confirmed order and starts no strategy Worker.

Use the original request ID to check the Journal and order evidence. A local acknowledgement does not prove venue acceptance or a fill. Reconcile an unknown result before any further request. Never use a new ID to retry an uncertain submission.

## Research sample

```powershell
$myr = Join-Path $myrProgram 'scripts/Myrmeon.py'
$sample = & $myrPython $myr research-example --config-root $myrConfig | ConvertFrom-Json
$env:MYRMEON_MCP_RESEARCH_CATALOG = $sample.catalog
```

Give the MCP host and workbench the same state, principal and catalog settings. The loopback workbench can open that principal’s existing Backtest history without a grant. Composing and submitting this sample through MCP requires the operator’s `research` and `data` grant for that principal. The first authorized Backtest submission starts its Supervisor. After submission, check `get_local_activity.backtest_service` for `ONLINE`. The sample writes its own catalog and three synthetic book rows. Keep the existing catalog for other studies. To repeat the same example use the existing catalog, `compose.json` and `submit.json` under `research-example`.

1. Call `list_datasets`, `get_dataset_quality {"dataset_id":"example-book"}` and inspect provenance, time bounds and book depth. Use the sample's `compose` object directly with `compose_strategy`.
2. Use the returned `request` directly with `validate_strategy_manifest`. Combine it with the sample's `submit` object and a fresh `command_id` for `submit_backtest`. Keep the same command ID for a retry of the same run. Poll `get_task` and read the fills and effective risk with `read_backtest_result`. The synthetic trajectory is designed for one buy and one close, with no fees. Query the same run in the workbench by task ID and wait for the fills table to populate.
3. The condition uses `AND` and `OR` with `items`. Every `COMPARE` compares `left` and `right`. `RAW_FIELD` selects an alias declared in the source bindings. Here the best bid/ask is in USDT per BTC. `decision_triggers` names a channel. `SET_STATE` updates strategy memory when its rule fires. Native order/fill receipts establish execution.
4. To test risk, copy the sample catalog, set the target's `risk.limits.max_order_notional` to `"1"` and repeat against the same input under a new command ID. Compare rejected actions and fills. Capital is `risk.capital` and risk amounts under `risk.limits` use decimal strings. `max_open_orders` and `price_band_bps` are integers. Keep the market's actual price and quantity grid for venue data.

A standalone CLI study of approved recorded data can use `myrmeon-replay --config FILE --out REPORT`. [Research workflows](research-workflow.md) · [Market catalog](capabilities/Market-data.md)

## Offline Paper sample and daily operations

Have the operator create a private `pg.json` using `config/pg.example.json` and the dedicated local database provisioned during installation. The operator types the database password privately into the file. Keep this file and the generated lane directory in a location whose Windows ACL the operator controls. The generated Journal and recovery configurations contain the connection settings.

```powershell
$myr = Join-Path $myrProgram 'scripts/Myrmeon.py'
$lane = Join-Path $myrData 'paper-btc'
$spec = Join-Path $myrConfig 'paper-btc.json'
$pg = Join-Path $myrConfig 'pg.json'
& $myrPython $myr lane-example --profile paper-spot --output $spec
$prepared = & $myrPython $myr prepare --spec $spec --pg-config $pg --lane $lane | ConvertFrom-Json
& $myrPython $myr start --lane $lane
```

Prepare once in a new directory. It writes the native configurations and external receipt paths, allocates loopback addresses, assigns the durable lane identity, and pairs the Journal database with the SimVenue recovery tape. `start` stays in a dedicated foreground terminal. The Supervisor owns Journal, independent SimVenue, Trading Service and Reader. The native boot file is created automatically and reused. Start checks current process readiness and reports the failed component path when blocked. If another program takes an address before first launch, resolve the local conflict before reuse. Preserve existing addresses and files after economic activity begins.

In a second terminal run the following and set the same environment on the intended MCP host or workbench before connecting. `status` combines current native Supervisor receipts and authenticated Service state.

```powershell
. "$myrProgram/scripts/Use-Myrmeon.ps1" -ConfigRoot $myrConfig -DataRoot $myrData -Lane $lane
& $myrPython $myr status --lane $lane
```

1. Inspect `reader_bindings` from prepare and `control` from status. A Worker READY receipt shows startup. Economic restore status, send control, authorization generation and orders or fills show separately. The default offline source sends a book snapshot and continuous deltas for about nine minutes, with no market network requests. A new Reader run starts when the lane is restarted.
2. For the sample, pass the prepare output's `paper_compose` object to `compose_strategy`. Validate the returned request. Submit the composed request with `submit_strategy_plan` under the matching principal. A valid lane delegation supplies authorization in that call. For individual review use the local operator flow in the [lifecycle contract](../mcp/LIFECYCLE.md). An active Worker targets one BTC of synthetic inventory. The example uses 500 USDT of hypothetical capital and the independent venue fills against its simulated book.
3. Read the actual installed Worker and decisions with `get_strategy_versions` and `get_paper_strategy`. Check the order, fill and settlement views and compare the simulator's `venue-tape.jsonl`. If an order is absent, look for the trigger and strategy reason, the live book and gate status, then the native admission reason. A quote without reconstructable depth supplies a research observation. For `QUANTITY_STEP`, check the actual configured or returned venue rules, the strategy's submitted quantity, and the lot-aligned result before changing a strategy. Keep the venue rules as observed.
4. If the Reader ends, observe its completed archive or reported interruption. A live source needs its own retained evidence before claiming continuous data. Switch to the optional public or loopback pair below by preparing a separate lane for that experiment.

### STOP, drain and retain evidence

```powershell
& $myrPython $myr stop --lane $lane --reason 'operator closing lane'
& $myrPython $myr status --lane $lane
& $myrPython $myr shutdown --lane $lane
```

STOP closes sending and preserves live obligations, including UNKNOWN outcomes and late fills. Inspect `memory_gate_closed` and `durable_ack`. If either is absent or `shutdown` reports `DURABLE_LANE_STOP_AND_SETTLEMENT_REQUIRED`, leave the Supervisor running. Inspect authenticated status, confirm order dispositions from the independent venue, and wait for the Journal durable prefix and reconciliation to agree. Repeat `shutdown` after the outstanding evidence is resolved. Positions can survive a settled stop. Closing a browser, cutting the terminal, killing an OS process, or deleting files does not record economic STOP. The managed shutdown ends Readers and Workers on the process side after economic drainage. An interrupted Reader archive may lack a completion attestation.

Run `start --lane $lane` again on the same folder to verify recovery. Preserve PostgreSQL, the boot file, all scoped records, journal stream, order namespace, Worker state and original venue tape. Compare recovered fill IDs and reservations with the pre-stop records. The normal same-lane recovery comes from the original Journal and simulator. A native or externally funded account may also need an independent `service.recovery.account_witness` path and SHA-256, tied to the same account/risk domain and durable prefix. Configure the evidence and recovery approvals before issuing Live authorization, because changes to Service JSON change the reviewed lane digest.

The startup decision appears in `service-status.recovery.json` when restoration is required. Economic restore, an economic recovery approval, generation-specific send approval and a parent STOP are separate controls. When configured, `recover --lane DIR` uses the only eligible economic recovery approval in the configured store. Select an explicit `--approval` only when a reference is needed to distinguish approvals. It leaves the persisted lane STOP in force. Desktop Manual-funded contracts require a fresh contract review and cannot use the following release. For a separately approved strategy eligible for generation-specific reauthorization use the native Control `start-recovered-paper` command with the scope-specific approval file and strategy. A Live restart cannot reuse a time-limited static grant or derive a Worker from a recovered allocation. A future-looking expiry after a clock correction is insufficient. Reconcile the original orders and positions before any new review. A durable parent STOP bars reauthorization. [Recovery policy](capabilities/Modes-and-operations.md#stop-restore-and-financial-responsibility)

### Diagnose a connection interruption

Read the authenticated lane status or the strategy exceptions view. `journal_backpressure` describes Journal admission. A controlled simulator connection reports its own `gateway_transport`:

| State | Operational meaning |
| --- | --- |
| `RECONCILING` | The writer lost its connection. The adapter retries the authenticated session, consumes the missing venue reports and delivers pending market images in order. Leave the lane running. |
| `AWAITING_RECOVERY_DURABILITY` | The recovered financial facts are in Core. Check the Journal durable prefix for progress. |
| `CONNECTED` | The transport can serve the current lane. Inspect `send_control`, strategy STOP and financial reservations for the actual authority to send. |
| `FAULT_BLOCKED` | Inspect the Gateway fault record. Changed venue identity or an inconsistent report prefix needs independent reconciliation before trading can resume. |

Native HTTP adapters report `REQUEST_SCOPED` for normal operation. Each request opens its own connection. Use venue reports, independent order queries and the fault log to judge the outcome of a particular request.

After a Service restart, `JOURNAL_RECOVERY_HEAD_MISMATCH` means the configured recovery database and the active Journal disagree on the durable sequence or its digest. Verify the original lane and database before retrying. Preserve the order namespaces, simulator tapes, STOP records and existing data. A late fill still settles while sending is stopped. Keep any unresolved UNKNOWN reservation until independent venue evidence resolves it.

### Repair an existing local Spot Paper configuration

This helper only checks a local Spot Paper configuration with compatible data and a missing recovery block. It cannot migrate an incompatible ledger or recover Live authority. For a previously run lane, use the existing Journal, SimVenue and Service JSON to produce a reviewed replacement Service config beside the original. This copies the Journal's exact private `pg` block and the original SimVenue `tape_path` after checking the account, market, IPC and timeline identity. Retain both configuration files and keep the existing boot, state paths, database, tape, STOP records and strategy artifacts.

```powershell
& $myrPython $myr repair-paper --lane $lane
```

After STOP and settlement, point the existing Service launcher at the reviewed candidate and start the same lane with the original prerequisites. Check economic restore, STOP and recovered fill identities. If the original database or tape evidence is unavailable or mismatched, collect the matching evidence before recovery.

## Public and offline Reader endpoints

For public Spot research on an instrument that has no suitable Reader, generate a read-only Paper lane with the existing local CLI. This profile contains zero capital and no strategy allocations or managed strategies. Use an approved PostgreSQL configuration. Repeat with a separate prepared directory for `ETHUSDT` if needed.

```powershell
$spec = Join-Path $myrConfig 'btc-public-research.json'
$lane = Join-Path $myrData 'btc-public-research'
& $myrPython $myr lane-example --profile paper-spot --public-spot-symbol BTCUSDT --output $spec
& $myrPython $myr prepare --spec $spec --pg-config $pg --lane $lane
& $myrPython $myr start --lane $lane
```

Readers continue in the native lane. In the Agent host, use the lane's authorized MCP connection and `get_market_snapshot {"instrument":"BTCUSDT"}` for the current book. Other Agents can use the same Reader and authorized reading path. If the book stays empty after the Reader becomes ready, inspect its Raw `reader-report.json` for transport state, WebSocket counts and errors. The Reader inherits the operator's actual approved exchange network setting, which may differ from the host's HTTP requests. [Network settings](credentials.md) · [Research without an installed strategy](capabilities/Market-data.md#research-without-an-installed-strategy)

For public Binance Spot replace the sample Reader's `fixture` field with both settings below. The Binance USD-M profile supplies its own independent REST host and WebSocket defaults. The public-WS depth-maintenance controls (`snapshot_depth`, `active_refresh`, `refresh_*`) are documented in [Market data](capabilities/Market-data.md#reader-and-data-semantics); the initial internal depth defaults to 5000 (Spot) or 1000 (USD-M Perp), while compact `publish_depth` stays independent.

```json
{"wire_public_ws":"OFFICIAL","wire_rest_base":"https://api.binance.com"}
```

For a controlled public-protocol peer on the same computer use its actual ports for both addresses.

```json
{"wire_public_ws":"ws://127.0.0.1:18524/stream","wire_rest_base":"http://127.0.0.1:18525"}
```

The WebSocket carries event updates. REST supplies exchange rules and a book baseline. A loopback WS paired with public REST is rejected during prepare. A single file-backed fixture makes neither connection. A public refusal such as HTTP 451 describes the observed endpoint attempt. It does not identify a replacement source.

The prepared lane checks the actual native Reader declaration against the Service's `market_sources`. The declared venue, product, instrument, channel and `authorized_scope` must agree on the entire declaration. A prepare refusal includes a requested and authorized scope difference. Use `myrmeon-reader --market-catalog` and `list_market_sources` for installed capabilities. Spot supports an explicit individual-trade stream `<symbol>@trade` as well as aggregate `<symbol>@aggTrade`. An individual-trade subscription can require adding `INDIVIDUAL_TRADE` to the reviewed Service grant. Strategy `source_bindings` request specific aliases, data fields and depth based on those capabilities. A grant remains an operator decision. [Market data](capabilities/Market-data.md)

## Native execution and Live

The following preparation procedure covers a separately approved static continuous strategy. For a manual order use [Manual Live](manual-live.md). A static strategy cannot serve as a manual ticket, and a draft cannot transfer an account to a different writer.

| Profile | Supported account and execution surface |
| --- | --- |
| `controlled-binance-spot` | Independent TLS loopback protocol peer with fixture credentials in the same operator's vault. Point `service.venue.addr` and `ca_der` to the actual peer and trust anchor. Provide its exact vault credential reference and revision, and a matching controlled strategy and allocation when testing sends. |
| `live-binance-spot` | Binance account UID and HMAC credentials in the local vault. The adapter checks venue rules and reports exact commission assets. Quote-sized `MARKET` buys use `native_order.quote_order_qty` in USDT principal, plus the configured fee reserve. A resting `LIMIT` uses the exact limit `price`, base `quantity`, and `time_in_force: GTC`. |
| `live-binance-usdm` | Match the account's One-way or Hedge mode. Use an approved account, instrument and margin policy. Specify side and exact base quantity. Set the appropriate `position_side` in Hedge. Use the reducing path for a request to reduce exposure, with `reduce_only` where supported by that mode. An opening market order needs reviewed visible-book risk authority. |
| `live-polymarket` | Use `discover_polymarket_markets` with `query` to find market candidates by name, then verify the contract date and confirm the condition, exact YES/NO outcome, token and derived instrument returned by discovery before using `read_polymarket_book`. Copy that outcome binding into both Reader and Service. A resting GTC/GTD uses share quantity and price. A FAK/FOK buy uses `total_pusd`, including fees, and an explicit maximum execution `price` derived from the authorized order intent. Configure the verified signer, wallet route, tick, fee and Polygon reconciliation source. [Polymarket instructions](../mcp/POLYMARKET.md) |

Have the operator provision credentials once in the private `myrmeon-control.exe credentials setup` window. An Agent on the authorized host can handle the remaining configuration and validation. Reuse the existing lane, account revision and grants when they already cover the intended strategy and operation. Requests for an authenticated account read, enabling sending and accepting the risk of a real order are distinct. An unchanged valid sending grant does not require another `live-authorize` invocation. Use independent local fixtures and a disposable database for protocol exercises. An optional per-strategy expiry covers only this reviewed program. The Live CLI assumes a trusted local operator environment. [Trading parameters](runtime-options.md#lane-preparation-and-exchange-pacing)

1. Copy the venue profile with `lane-example --profile PROFILE --output FILE`. Set approved economics, venue rules, Reader source and market grant. Preparation reads the current redacted account revision. Set `--account` if several accounts match. The Live examples use zero capital until the operator provisions the approved values and strategy allocation. For Polymarket copy the same market object into `reader.polymarket_market` and the execution claim, and retain the derived instrument and asset ID. The sample RPC hostname is a placeholder. Avoid putting access tokens in RPC URLs or exported configuration.
2. Compose a native strategy with the selected execution scope, `PLACE_NATIVE` action and an explicit `order_deadline_ns`. Run `prepare --spec FILE --pg-config PG.json --lane NEW-DIRECTORY --strategy-request COMPOSED.json` once, using `--strategy-request -` to read the same JSON from stdin if useful. Prepare validates the manifest and program, binds the exact Worker and reports the effective price band, deadlines and local send rates. A separate `live-request` pass is optional. [Native action fields](capabilities/Strategy-and-learning.md#venue-native-orders) · [Trading parameters](runtime-options.md#lane-preparation-and-exchange-pacing)
3. For a new or changed Live lane, use `live-inspect --lane DIR` to save and review the endpoint, account revision, Worker program and lane SHA-256, validity, capital and risk. If verified private-read evidence for this account revision is missing, run the authorized `live-verify --lane DIR` and check for `LIVE_ACCOUNT_READ_VERIFIED`. When the exact lane lacks sending authority, use the existing reviewed `live-authorize --lane DIR` path. The local entry binds the verified revision to the reviewed Service digest. Existing gates still apply to execution.
4. Start only the approved behavior using `start --lane DIR`. Inspect `status --lane DIR` for Service and Worker readiness and the current sending state. Separate the proposal/Worker receipt from actual venue acceptance, resting status, fills, cancellation and UNKNOWN. If the order is below a minimum or fails a tick/lot step, keep the submitted amount unchanged and report the exact product filter or refusal. If the credential state or account scope blocks launch, show that gate instead of retrying under another account. Reconcile an uncertain send before any further request. [Credentials](credentials.md)

### Several contracts on one Live account

Each real trading account has one authoritative Live recovery owner. In a static native Spot Service configuration, several preconfigured strategies can use that owner. They share one account ledger, with separate strategy IDs, opening allocations and approved programs. Standard `prepare` builds one fixed Live Worker. Keep the approved Service for that wallet. A different API key creates no additional capital or authority.

For one-way USD-M, each reviewed symbol has a fixed owner. Margin collateral and order notional are distinct. The entire crossed wallet remains liable across symbols.

<a id="set-up-a-capital-managed-live-owner"></a>

### Review the Live account and strategy authority

1. Verify the registered service, account revision, recovery evidence, fees and limits. Account activation grants no permission to submit an order or start a strategy. An expired or rejected legacy approval cannot be replaced by a new order review.
2. On desktop Binance Spot or Polymarket, use [Funds & risk](desktop-funding.md) to authorize principal for specific strategies in the Manual book. Confirm the allocation before activating a strategy. Check the amount, strategy ID, task and original instrument. The account balance and grant limits both apply. Retained cash stays in the book under its existing trading limits. See [cash books](cash-books.md).
3. Review the continuous program, contract generation, expiry and per-order limit independently. Confirm the exact contract after native preflight. Reusing a funded book does not draw the principal again. A loss cannot trigger an automatic top-up. Resolve outstanding orders and positions before returning eligible principal.
4. A manual order spends only available funds or settled inventory in Manual. It has no right to use a strategy's allocation. A separate static continuous strategy keeps its own reviewed opening, program and allocation. Never add a second service to the same wallet.

The retired unallocated Live pool cannot be created or imported. Ordinary MCP exposes neither capital controls nor direct submission. A Live proposal requires local confirmation. Keep the original operation ID and check the durable receipt after a timeout or missing response.

#### Authorize a dedicated Binance USD-M account

Manual USD-M orders use the same native confirmation flow and account identity as Spot and Polymarket. Check the one-way, single-asset cross-margin configuration and explicit initial and maintenance margin bounds. Review position ownership, current margin, leverage, open orders, fees and funding across the Futures Wallet. Strategy limits do not cap the wallet's liquidation exposure.

Use the separately approved static continuous strategy workflow for USD-M, with each additional symbol bound to its own strategy ID. It does not support transfers of Manual principal or attachment of a continuous strategy to an existing manual account. Existing positions require reconciliation with their original owner. Signing a new program cannot transfer a position or its funding history.

#### Continuous strategy recovery

An ordered CPU Candle continuous contract uses `online.candle` version `2`, backend `cpu`, a pinned `PLACE_NATIVE` program and an explicit order deadline. The other components in the plan must support Live. Native compose records `MANAGED_ORDERED_CANDLE` for the exact artifact, and the managed Service supplies the private Worker ticket and ordered `ORDERED_AD_V3` input. The Binance Spot controlled fixture verifies native model adoption, exact same-Service continuation and replacement by a separately scoped contract version. Cross-Service restoration requires independent continuation evidence and preserves the historical model fence while that proof is missing. [Candle settings](../mcp/CANDLE.md)

A restart restores economic responsibility first. Verify the Journal, checkpoint, pending orders, fills, fees and current exchange observations. Desktop-funded contracts require separate execution authority after restart. An observed expiry closes the contract generation durably. A clock correction or replay cannot reopen it. STOP, missing evidence or an expired grant keeps sending closed. [Stop, restore and financial responsibility](capabilities/Modes-and-operations.md#stop-restore-and-financial-responsibility)

A scoped release applies only to newly eligible inputs. A placement or cancellation from a pre-release input stays blocked even when two books share the same account generation.

### Submit a prepared single-execution contract

**Isolated simulation only.** `prepare --single-execution-id ID` is limited to `PAPER` and `LIVE_CONTROLLED`. Production Live rejects static single-execution grants. For a real order use the [manual request flow](manual-live.md#personal-requests-and-recovery). The retired MCP tool `submit_single_contract` cannot submit a request.

For a prepared Paper test, bind the exact fixed Spot order, strategy manifest and program. Preserve the execution ID and both digests returned in `single_contract`. Install and activate the reviewed program under the simulator's separate approvals before arming it through native control. Verify the original receipt and order state after restart. The source checkout includes `tools/check_prepared_paper_once.py` for this isolated test.

A controlled capital test can use a reviewed `SINGLE_EXECUTION` preflight and `capital submit-single-contract` only in `LIVE_CONTROLLED`. Keep the same operation ID and exact reviewed arguments for receipt lookup. Never use a second lane or a new ID to retry an unknown result.

Summarize the checks with the lane identity, account revision, Worker/install version, send generation, order IDs, actual venue reports, fee assets, reconciliation results and STOP durability. Keep protocol fixture receipts, private read verification and any separately authorized actual execution evidence traceable to their own sources.

## Optional child process restart

Omit `auto_restart` for the existing manual behavior. On a new lane include this top-level field in the lane specification. The launcher copies it into the product Supervisor configuration. Only select components that are configured in this lane.

```json
{
  "auto_restart": {
    "components": ["service", "reader", "worker"],
    "max_restarts": 3,
    "backoff_ms": 1000
  }
}
```

After a successful initial startup, the Supervisor can restart these children on an abnormal exit. Each component has its own budget for the lifetime of the Supervisor. Defaults are three attempts and a one-second initial delay. Allowed ranges are 1 to 16 attempts and 200 to 60000 ms. Delays double up to 60 seconds. A clean exit does not request a restart. The Journal and simulated venue must remain healthy. A replacement Worker or Reader waits for Service readiness. STOP evidence, a shutdown request for this launch or a changed child configuration cancels pending restarts. A readiness timeout leaves the process under observation without spawning a duplicate.

Read the component PID, restart_state and restart_attempts in supervisor-report.json. PROCESS_READY means the new PID reported readiness. Always check Service send_control, durable recovery, open orders and account evidence separately. EXHAUSTED, CONFIG_CHANGED or READINESS_TIMEOUT requires operator investigation. The Supervisor issues no recovery grant, cannot clear a STOP and does not rewrite witness or attempt files. For eligible rolling lanes a surviving Service can [reattach the original Worker](interval-series.md#worker-only-recovery). Other lanes retain their original installation rules. Do not kill a healthy economic owner or remove attempt records to force a reinstallation.

This policy covers native product lanes. It does not wrap standalone research jobs or restart the Supervisor after OS shutdown. Keep using the normal STOP and shutdown procedure.
