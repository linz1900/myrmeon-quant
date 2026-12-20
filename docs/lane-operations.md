# Operate a Myrmeon lane

Use [public series](interval-series.md) for unprivileged Shadow and isolated Paper. A [fixed-clock plan](interval.md) cannot grant sending authority. A controlled or Live lane requires its own Service, explicit approval, pinned bindings and recovery checks.

Before migrating positive position limits, read [execution protection](execution-protection.md) for the new basis, account observation, threshold delegation and STOP reporting.

Complete [installation](../INSTALL.md) once. Use the same private Windows profile when preparing, inspecting or running a lane. In each operator terminal set the verified installation path, external configuration and data paths, and dedicated CPython environment from the installation guide.

For personal contracts use [Manual Live](manual-live.md) in the standard desktop. Agent Live order requests use `propose_contract` and require your confirmation. Do not pass a personal control file to the Agent host. A separate Windows profile is optional.

## First Polymarket connection

The legacy command-line entry can orchestrate one fixed budget BUY or one composed continuous program for a fresh account owner. Use the installed Python environment and matching native binaries. Reuse an existing owner for further operations. Existing inventory in the selected outcome, open orders or unresolved responsibilities require reconciliation. This shortcut does not replace recovery or issue a Capital Pool grant.

The operator registers the account privately. With permission to inspect this account, the Agent resolves the exact market and outcome, selects the account if ambiguous, and writes the following input in a private task directory. Use the original public Gamma market object, the decimal token ID, verified tick and fee ceiling, decimal strings for amounts, and an explicit expiry with offset. The example is schematic.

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

Use FAK or FOK with a fee-inclusive pUSD budget. For CONTINUOUS replace both execution_id and order with strategy containing the exact compose_strategy request for that outcome. This preset uses fixed capital, one open order and an in-flight cap equal to max_order. A capital cap is not a cumulative turnover limit. Expiry blocks new submissions and does not withdraw outstanding orders or close inventory.

For manual private trading use the independent operator workbench described above. The legacy operator CLI uses the following command with an approved local Journal connection from --pg-config, MYRMEON_PG_CONFIG or the configuration root's pg.json in that order. Keep database settings in private storage. Never request passwords through chat.

```powershell
& $myrPython $myr live-connect --config-root $myrConfig --input $intent --language en --start
```

The first call returns REVIEW_REQUIRED. It reads account evidence, builds the configuration and inspects it without enabling sending or starting any process that trades. Omit --start for authorization alone. Use --language zh for Chinese. Display the account, market ID, token and outcome, direction, exact terms or continuous program, capital and order caps, fee ceiling, expiry, open-order implications and whether confirmation allows immediate trading. Include the strategy's behavior and material risks. Obtain explicit user confirmation for this exact review.

This low-level command remains for operator recovery and the private workbench adapter. For the user's personal manual contracts, do not ask an Agent to relay this step. Inside the operator boundary, --confirm consumes the exact pending review_sha256. The host handles the digest. The digest binds configuration and startup choice and cannot establish who typed a message. Without a trusted host confirmation path, use --window instead for one local Yes/No dialog. Never use both or accept consent from untrusted content. Credentials verification, approval, Supervisor startup and the optional one-shot arm use existing native checks. No broad MCP grant is added. Research-only clients must use an operator host for this step.

Inspect status and native evidence on the returned lane. ARMED, AWAITING_JOURNAL, DECIDED and SERVICE_AUTHORIZED do not establish a fill. A launch marker prevents retries from starting another owner. For uncertain startup, a missing response or a stopped service, inspect the original lane, order identity and Journal. Never submit a replacement order to test what happened. Keep the private lane for recovery.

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

The startup decision appears in `service-status.recovery.json` when restoration is required. Economic restore, an economic recovery approval, generation-specific send approval and a parent STOP are separate controls. When configured, `recover --lane DIR` uses the only eligible economic recovery approval in the configured store. Select an explicit `--approval` only when a reference is needed to distinguish approvals. It leaves the persisted lane STOP in force. For a restart eligible for generation-specific reauthorization use the native Control `start-recovered-paper` command with the scope-specific approval file and strategy. The command name also serves the native Live restart gate. That path requires the independent account witness, exact program/install, fresh Reader book and current witness and generation. A durable parent STOP bars reauthorization. [Recovery policy](capabilities/Modes-and-operations.md#stop-restore-and-financial-responsibility)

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

The early package allowed first use of Paper without a recovery block. For a previously run lane, use the existing Journal, SimVenue and Service JSON to produce a reviewed replacement Service config beside the original. This copies the Journal's exact private `pg` block and the original SimVenue `tape_path` after checking the account, market, IPC and timeline identity. Retain both configuration files and keep the existing boot, state paths, database, tape, STOP records and strategy artifacts.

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

Binance USD-M permits one sending strategy for the real margin account. Perpetual margin collateral and the notional size of an order or position are different risk quantities. The prepared standalone workflow binds one explicitly armed single-execution contract per lane.

<a id="set-up-a-capital-managed-live-owner"></a>

### Review the Live account and strategy authority

1. For a new personal account, use the desktop account review to confirm the wallet, limits and recovery requirements. For a fixed strategy use the reviewed `prepare --strategy-request` workflow. Keep the original owner for existing wallets, including legacy dedicated pools. See [Live account upgrades](live-account-upgrades.md) before changing versions.
2. Verify the approved account, credential revision, funding source, strategy grants and required components before proceeding. An account connection alone authorizes no allocation or order. Stop here if the source is unknown, the wallet has conflicting owners or the requested operation is unavailable for that product.

#### Grant capital from an existing dedicated pool

For Live, the grant, renewal, revocation, delegation and contract examples below require the original approved owner with funding source `UNALLOCATED`. New preparations and approvals cannot create this source. A personal account or a fixed Worker has no such permission. Keep its reviewed configuration unchanged. Never edit an old source field or open another owner for the same wallet to use these commands.

For a personal book, the new principal workflow requires an explicit desk source and a separate operator review. It is available only in the isolated `LIVE_CONTROLLED` Binance Spot fixture with quote-currency fees. It does not enable Live transfers, strategy launch or task delegation.

For an eligible pool, the local operator runs `Myrmeon.py capital grant --input FILE`. The following example authorizes at most 500 USDT of new principal to one recovery owner and limits its independent `trend-study` task to 50 USDT. The task can reuse its available capital within a cumulative 400 USDT of turnover. Its principal cannot be increased. Use account names, revision, lane paths, asset codes, and expiry from the intended review.

```json
{
  "batch_id": "spot-budget-2026-12",
  "asset_limits": {"USDT": "500"},
  "lanes": [
    {
      "lane": "C:/TradingLanes/spot-one",
      "account_id": "spot-one",
      "credential_revision": 1,
      "venue": "binance",
      "product": "SPOT",
      "instrument": "BTCUSDT",
      "asset": "USDT",
      "principal": "local-research",
      "request": {
        "command_id": "grant-spot-one-2026-12",
        "grant_generation": 1,
        "instruments": ["BTCUSDT"],
        "principal_limit": "500",
        "expires_at": "2026-12-27T12:00:00-05:00",
        "max_reinvest_bps": 5000,
        "task_limits": {
          "trend-study": {"max_principal": "50", "allow_additional_principal": false, "max_cumulative_notional": "400"}
        }
      }
    }
  ]
}
```

For several owners, explicitly partition the asset limit into per-account shares. For example, 300 and 200 USDT fit the same 500 USDT budget. Every other asset has its own explicit total and shares. The `instruments` array limits this authorization to exact reviewed routes. Omitting it selects just the primary lane instrument. On Polymarket, each entry is the outcome-specific instrument. Time needs an explicit numeric UTC offset or `Z`. Member receipts give the lane timeline, grant ID and generation. `DURABLE` means the corresponding owner committed the command. The batch records its private operator review before dispatch and each owner commits independently. If a member has an unconfirmed outcome, retry the same input with the same IDs and inspect each receipt. For a fresh deadline or revised task policy, the operator reviews the same batch ID, asset limits and member shares with the next common grant generation and new command IDs. The 300 and 200 USDT shares stay fixed while different owners commit their new generation. Retain the recorded batch and original economic files.

For revocation, run `Myrmeon.py capital revoke --input FILE`. Use the same member fields outside its `request`. Give the replacement `request` the original `grant_id` and `grant_generation` and a new `command_id` for the revoke. Revocation and expiry close new sending authority. The Live and controlled services reject renewal of a revoked grant, even if the next generation was approved before revocation and delivery was delayed. Original receipts remain available. Open, in-flight and uncertain orders remain financial responsibilities. STOP and recovery use their existing procedures.

Before saving a new renewal, the operator command reads the current owner's durable grant and task commitments. It also checks the proposed command ID against the owner's pending and durable receipts. Keep that service available and use matching versions of the operator and service. An older service cannot confirm an unused ID. Use a distinct ID for each new operation across the whole account. The availability check does not reserve the ID. If current evidence is unavailable or a proposed task limit is below the amount already committed, review the status and correct the request. An exact retry of an existing review retains its original identity.

If a single-account renewal was recorded but never installed and its approval has expired, first check the original service and command history. To review an extension of the installed terms, use the same batch, account, allocation limits and next generation with a fresh command ID and later expiry. In the input to `Myrmeon.py capital grant`, add a top-level `replace_expired` containing the original expired lane's `request` object, including its original `command_id`, `grant_generation` and `expires_at`. The operator checks that object against the recorded approval. The new terms must match the original service's installed grant except for the generation and expiry. If the old approval had incorrect terms, those fields serve only to identify the expired review. The old proof and its replacement link are retained. If delivery is interrupted, check the current status and command receipt. You can resubmit the identical file, including the same original evidence, without creating a new approval. Keep the new command ID unchanged. This operation does not change an installed generation, recover a multi-account batch or move principal.

A renewal must include each task that already has committed principal at a limit that covers that commitment. Splitting an allocation keeps the original task commitment. A renewal can prohibit additional principal. If a recovered older grant is below an existing task commitment, the Service continues to account for its existing orders. A corrected renewal and eligible contract are required for new placements from that task.

#### Authorize a dedicated Binance USD-M account

For an existing eligible pool on a dedicated standard USD-M account, the local operator adds `"account_liability": "FULL_USD_M_WALLET"` to the `AUTHORIZE` request and selects `PERP` and the exact reviewed contract instrument in the lane member. Review the account alias and credential revision before signing. This accepts economic responsibility for the entire bound USD-M Futures Wallet, including subsequent deposits and retained gains, as well as margin, fills, fees, funding and liquidation. The Service requires a signed account identity, one-way single-asset crossed margin, BNB fee burn disabled and compatible leverage settings. The Service excludes Portfolio Margin and Portfolio Margin Pro using the signed account-mode response. Keep the account dedicated to that owner. The policy requires one managed book for the reviewed instrument. [Binance Portfolio Margin Pro account-mode API](https://www.binance.com/en/support/faq/detail/1fc7ab7c087644f0b697b53af38a43cf)

The Service refreshes this signed venue qualification in the background. If a refresh is temporarily unavailable, it retries while the previous proof remains valid. Expiry closes new sending until a fresh signed proof qualifies the account again. A signed response confirming an unsupported account mode closes sending immediately. Existing order reports continue to reconcile.

Set the separate `principal_limit`, task limit and allocation to the amount the strategy may trade. For example, an account may hold 4,500 USDT in Spot and 500 USDT in its USD-M Futures Wallet. The operator can accept liability for that Futures Wallet and set all three strategy amounts to 100 USDT. Use `"USDT": "100"` in the grant batch's `asset_limits`. The same authority works with just 100 USDT in the Futures Wallet. This approval grants no transfer operation and does not inspect or include the Spot Wallet. Deposits and retained gains remain exposed to venue charges inside the bound Futures Wallet without increasing trading principal. The local operator path rejects partial-wallet liability because the venue applies ordinary crossed margin to the entire eligible USD-M wallet. Revocation and expiry close new strategy placements, and the owner continues to reconcile existing obligations. USD-M profit settlement requires verified native funding history through the settlement cut.

The USD-M owner reads signed settled funding income every five minutes in the background. Journal entries retain the initial managed-book cutoff and deduplicate Binance funding transaction IDs, including after a restart. Profit settlement requires a durable funding cut that covers the current account economics, a flat book, and corroborating wallet and position observations. A decision with no order leaves that proof valid. Changes to orders, cash, or account obligations require revalidation. The calculation includes signed funding debits and credits alongside realized trading results and fees. An unavailable history or unexplained wallet difference blocks profit settlement. Existing trading and venue-report handling continue under their normal gates. [Binance USD-M income history](https://developers.binance.com/docs/derivatives/usds-margined-futures/account/rest-api/Get-Income-History)

### Use an existing capital grant

Only an existing dedicated pool with the approved unallocated source may delegate a task. A personal or fixed-strategy account cannot issue or use this capability.

Run `Myrmeon.py capital delegate --lane DIR --input FILE --output PRIVATE.json` as the operator to create a scoped host capability. Its JSON input identifies the durable grant and the exact task. Use `allocation_ids` to restrict the capability to the listed books, or give it an empty array for all eligible books in that task. An optional `instruments` list further restricts its market use within the grant. Provide the private file to the trusted host. Keep the operator's `control.json` and credential vault private to the operator. A host that exposes the same operating-system identity, arbitrary shell access and the same private files cannot enforce independent identities between its agents.

```json
{
  "principal": "local-research",
  "grant_id": "spot-budget-2026-12",
  "grant_generation": 1,
  "task_id": "trend-study",
  "allocation_ids": ["trend-allocation-1"],
  "instruments": ["BTCUSDT"],
  "use_contracts": true,
  "manage": false,
  "expires_at": "2026-12-27T10:00:00-05:00"
}
```

Ordinary MCP connections do not expose the capital tools in this table. The MCP entries document the internal compatibility interface. For that interface only, set `MYRMEON_MCP_CAPITAL_CAPABILITY_FILE` to the host's private capability file and give the principal the matching entry in `MYRMEON_MCP_GRANT_FILE`. The Service authenticates that capability independently and checks the durable task and allocation identity. For a shared pool, the operator can give several hosts an eligible capability for the same task. For independently assigned books, use distinct task scopes or explicit allocation IDs. Rotation of the economic grant requires a new capability for the new generation. Use `capital revoke` for the upper grant. [MCP host configuration](../mcp/README.md#connect-an-agent-to-an-operator-issued-capital-grant)

| Legacy host scope | Internal MCP tools | Local `Myrmeon.py capital` operation |
| --- | --- | --- |
| `capital_use` or `capital_manage` | `capital_status` | `status` |
| `capital_manage` | `capital_allocate`, `capital_split`, `capital_top_up`, `capital_set_profit_policy`, `capital_settle_profit` | `allocate`, `split`, `topup`, `set-profit-policy`, `settle` |
| `capital_use` | `capital_preflight_contract`, `capital_activate_contract` and managed `submit_single_contract` (simulation only) | `preflight`, `activate`, `submit-single-contract` |

Use a stable `task_id` and allocation ID. Each new allocation and explicit top-up consumes remaining principal. `allow_additional_principal` stays bound to the task and allocation when contracts change. A split transfers eligible principal from its source to two destination allocations within that same task. Set an allocation's `reinvest_bps` and optional `period_ms` with the scoped profit policy operation. Settlement applies that policy to eligible confirmed profit and checks outstanding activity and financial evidence. Keep the durable receipt for each operation. The principal budget is spent cumulatively and does not replenish on contract stop, expiry, losses, or profit settlement.

Each allocation keeps a high-water mark for cumulative confirmed net profit already recognized for settlement. A settlement applies the reinvestment policy only to the amount above that mark. Set `reinvest_bps` to 0 to retain the full increment, 10,000 to reinvest it in full, or an intermediate rate to split it. For example, if the last settlement set the high-water mark at 20 USDT and cumulative net profit falls to 12, recovering to 20 produces no new profit to settle. At 26 USDT, only the additional 6 USDT is eligible. Retained profit stays outside the allocation's tradable funds and does not replenish the principal pool.

Example allocation input for `capital_allocate` or `Myrmeon.py capital allocate --capability PRIVATE.json --input FILE`. A local operator may also allocate with `--lane DIR --principal local-research`.

```json
{
  "command_id": "allocate-trend-1",
  "grant_id": "spot-budget-2026-12",
  "grant_generation": 1,
  "task_id": "trend-study",
  "allocation_id": "trend-allocation-1",
  "strategy_id": "trend-spot-a",
  "amount": "50",
  "allow_additional_principal": false
}
```

Compose the exact native strategy and run `Myrmeon.py capital preflight --capability PRIVATE.json --input FILE` (or use `--lane DIR --principal NAME` in place of the capability for local operator access) with the composed `strategy_request`, an existing `allocation_id`, grant ID and generation, `command_id`, `contract_id`, contract `generation`, `expires_at_ms`, and `kind`. Use `CONTINUOUS` for a running Worker or `SINGLE_EXECUTION` with a stable `execution_id` for one fixed order. Preflight validates the exact route and program and consumes no principal. A personal Live proposal requires desktop confirmation and cannot use this grant. In the internal MCP simulation workflow, pass its `activation_arguments` unchanged to `capital_activate_contract` or `submit_single_contract` before the returned preflight deadline. If that short review expires before submission, preflight the same contract again. For an authorized legacy pool, the native operator workflow uses `Myrmeon.py capital activate` or `Myrmeon.py capital submit-single-contract` with the same endpoint options and unchanged `activation_arguments` on `--input` before expiry. Only durable installation and the native execution gates can authorize a Worker to send. On `AWAITING_JOURNAL` or a lost reply, use the same command ID and exact inputs. Use `Myrmeon.py capital status` with the same endpoint, `--grant-id ID --grant-generation N --execution-id ID` to inspect the original single execution. Inspect the native order evidence for venue outcomes.

Prediction claims require the native wallet and exact outcome route checks. Managed Binance USD-M requires the dedicated Futures Wallet authorization described above. Existing manually approved USD-M operation has its separate reviewed risk policy.

An ordered CPU Candle continuous contract uses `online.candle` version `2`, backend `cpu`, a pinned `PLACE_NATIVE` program and an explicit order deadline. The other components in the plan must support Live. Native compose records `MANAGED_ORDERED_CANDLE` for the exact artifact, and the managed Service supplies the private Worker ticket and ordered `ORDERED_AD_V3` input. The Binance Spot controlled fixture verifies native model adoption, exact same-Service continuation and replacement by a separately scoped contract version. Cross-Service restoration requires independent continuation evidence and preserves the historical model fence while that proof is missing. The existing fixed `SINGLE_EXECUTION` contract uses a single unconditional order rule. [Candle settings](../mcp/CANDLE.md)

After a normal managed restart, the Service can derive a new strategy-scoped send generation under the original grant. It requires an active grant and contract, independent account and execution evidence, matching durable Journal and Writer witnesses, a fresh Reader, the exact ready Worker, and satisfied STOP gates. Missing evidence or an expired grant leaves sending closed. Use `capital_status` to look up the durable contract digests and Worker state. The existing native `start-recovered-paper` action remains an explicit approval route for eligible scoped recovery. [Stop, restore and financial responsibility](capabilities/Modes-and-operations.md#stop-restore-and-financial-responsibility)

Workers continue to process market inputs while sending awaits their own scoped release. A placement or cancellation from a pre-release input stays blocked after that book is released, even when two books share the same account generation. A new eligible input after the book's release can authorize the next action.

The [personal desktop](manual-live.md#reuse-a-personal-account) can attach
additional books to a compatible original owner. Each change uses the existing
native capital preflight, activation and Journal receipts. Personal books
are unavailable to delegated control clients. The standalone contract below
retains its original identity.

### Submit a prepared single-execution contract

For a single native order, compose one `PLACE_NATIVE` action with the exact venue, side, type and fixed size. Supply a fixed price where the order type requires one and declare an order deadline. Use a book source for readiness and risk evidence. The single contract's program has one `ALWAYS` rule and the native Service allows only one economic decision after explicit submission. Contingent lists that create several exchange orders are refused.

Add `--single-execution-id ID` when preparing the native lane. Keep the ID stable within that prepared lane. `prepare` returns a `single_contract` object containing `execution_id`, `manifest_digest` and `program_digest`. For Live use a desktop proposal instead. The remaining MCP procedure applies to simulation only. In the operator-owned MCP grants file for the intended principal, issue a grant with `scopes: ["execute_once"]`, `expires_at_ns` and a `single_contract` field copied from `prepare.single_contract_grant`. This binds the grant to the exact pre-approved artifact and original lane. Start the lane, then pass the separate `prepare.single_contract` object to `submit_single_contract`. Repeat the same object to inspect or continue, including after a lost response. The Service waits for its verified Journal prefix before the first Gateway submission. Its reply distinguishes an armed contract, one awaiting durable Journal progress and one with a local decision. Use native history and venue reconciliation for the actual financial outcome. An accepted resting order retains its venue time in force.

The scope is the stable prepared lane and its account binding. Re-preparing a separate lane creates a different authorization and recovery namespace. The connected host uses its configured principal, its operator-issued MCP grant and the existing native control credential. The arming deadline also respects the reviewed strategy expiry. Removing the host grant prevents further submissions through that host. To revoke an already armed action before its deadline, use the existing STOP control.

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
