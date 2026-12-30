# Operate a Myrmeon lane

## Reading retained order status

For a scoped restart, the first account observation loads the durable inventory guard. After a recorded order misses both lookups the attached monitor continues trade discovery. A process can report readiness while a historical scan retries. Current wallet verification still requires its own reads. A failed current token comparison can delay this stage.

At review, Journal acknowledgement and first write, use the proposed order's resources, direction and predecessor evidence. A newly unconfirmed purchase can affect the same book's sale. A different instrument or a noncrossing independent book can remain usable. When the result is unclear, check [the status guide](../TROUBLESHOOTING.md#when-an-order-result-is-unknown).

A running Service, an active send grant and a completed historical audit are separate states. Check the recorded STOP first. Refreshing an account updates observations and does not grant permission. If the original writer was stopped, its existing resume procedure still applies. A missing historical order remains visible with its cash or inventory and fee reserve. Use its original request for status. Never create a replacement to test whether it filled.

A different intended request can use remaining resources during a background audit. For example, a resting buy with its full cost already reserved need not wait for a historical trade page to supply a balance credit. This gives no credit for an unposted sale or an unconfirmed release. The original order still owns the reserve. A confirmed shared accounting discrepancy requires corresponding evidence. A dispute confined to the ordering of claim executions affects sales using that inventory. The account page reports the stage, field, local row and retry state separately from the send gate. See [ADR 0215](adr/0215-request-dependencies.md).

## Start the original Journal database at Windows sign-in

Run the packaged scripts/journal_database.ps1 under Windows PowerShell with -Action Enable, -BinDirectory, -DataDirectory and -Port while the original loopback PostgreSQL 16 cluster is running. Use the exact existing directories and port. The current user's Startup shortcut invokes a pinned copy in %LOCALAPPDATA%\Myrmeon\JournalLogin. Check last-login.json there after sign-in. Use -Action Status to inspect the registration or -Action Start to check or start the registered database. Use -Action Disable to remove the shortcut without stopping the server. Rebind after a verified change of tools or cluster. No trading process or grant is started by this action.

In the account view, distinguish a stopped new order entry from an offline process. Startup evidence describes the original replay. The latest failed review identifies the stage of the subsequent attempt. Preserve the old order and reservation. An order missing from a lookup has no confirmed final outcome. Only use the existing owner resume action when available.

## Legacy maintenance refusal during an upgrade

Keep the original session running for ordinary reconciliation. For an explicitly authorized offline upgrade after CURRENT_DURABLE_STOP_REQUIRED, see [ADR 0213](adr/0213-offline-maintenance.md). The operator must prepare the handoff while the original writer is still reachable. Save other work before signing out. On signing in, allow the one-time installation to finish before opening the desktop. The task neither signs out the user nor stops a process.

In the private handoff directory, inspect install.json for the installer result, installed.json for selection and shortcut verification, and window.json for a responding window. A missing file is unconfirmed. On error inspect error.txt and install.err, then check current.json before retrying. Preserve the original lane, database, history and holds. Never submit the old request again to check its outcome.

## A previous order has no verified result

Keep the original request ID. Check the account connection and the local service separately. A working exchange read can coexist with a stopped local writer. The service retries missing observations without submitting the old request. Reserved funds remain assigned to the original order. A missing result does not mean that the exchange rejected the order.

If the service shows retained orders and offers the existing resume action, check the account and resume that writer. An explicit emergency stop still applies. A new draft creates a separate request with its own review. Use it only for an intended new placement. The original receipt remains available and cannot be resubmitted by refreshing. An insufficient balance or missing price for that request does not revoke the account. Shared account discrepancies and missing journal evidence require reconciliation. Never replace a pinned account witness with an empty file.

A new order can briefly show `AWAITING_ACCOUNT_RECHECK` while the service refreshes the account observation. A request set to `NO_WAIT` stays unsent during that check. A resting GTC limit can wait only when its submitted terms say `UNTIL_DEADLINE`. The same request then proceeds under its original review and deadline if its own conditions are met. Do not click again to replace it. Existing account limits and the maximum remaining cost of earlier orders still apply. A reservation is not a posted fee.

## Account connection and local service checks

In Settings → Accounts, **Refresh account connection** requests a new exchange read and asks the running local service for a fresh balance check. Check the two results separately. If the local check is queued, wait for its own timestamp. A stopped service needs a separate recovery action. If the service changed during the read, reload its status and refresh again. This button cannot start a writer or authorize a placement. A saved connection failure may predate a proxy change. Public market access alone does not establish wallet authority. When the account response cannot be verified, check the displayed reason before replacing credentials. For a rejected request, check the system clock and the signing wallet associated with the API credentials. For an unavailable response, check the network and proxy. A wallet authority warning calls for checking the Polygon connection and the funding wallet binding.

**Check local trading service status** reads local status and shows the check time. It does not restart the service. An earlier startup failure is historical even when a later exchange read succeeds. If the original process may still be running, preserve its supervisor report, Journal readiness record and service fault history. Do not start another copy. **Resume local service** remains a separate operation subject to the original recovery checks. An unconfirmed emergency stop is neither a confirmed stop nor permission to trade.

## Shared cash and continuation

Select automatic continuation when approving a supported continuous strategy if it should resume after an interruption. Keep the same writer history, contract, grant and worker files. A strategy listed as independently resumed can send a new decision while general sending is still closed. Emergency stop still takes precedence. Legacy contracts, one-time requests, external callbacks, online models and missing checkpoints do not automatically continue through this option.

Manual requests and new participating strategies spend settled free cash in the same settlement currency within their own limits. Of 20 available, an accepted request reserving 15 including estimated fees leaves 5. The venue lock on that same order counts once. The local available amount can differ from the exchange display because other holds, unsettled amounts and contract limits apply. Keep the original ID when checking an uncertain request. The service releases a hold only on verified evidence.

## 2.5.0 Windows rebuild 2 · PAPER recovery

**Order numbers.** On the [opted-in local Spot simulator](../../plans/2.5.0/evidence/engine/08-client-range.md#supported-writer), inspect `paper_client_ids` in Service status. When `renewal_pending` is true, only confirmed ordinals are usable. `PAPER_CLIENT_ID_RANGE_EXHAUSTED` refuses new batches that do not fit. Recheck the original decision before sending a different request. `AWAITING_EPOCH_PIN` means the Service is verifying a local write. For `BOUND_UNVERIFIED`, preserve the lease, epoch, handoff record, Journal and simulator histories together. Never reset the namespace or assign the next number from visible orders.

**Interrupted Workers.** With the original Service running, check each strategy's `worker_recovery` separately. After loss of the Service, inspect `interruption_recovery` in `strategy-status`. `RECONCILED_STOPPED` confirms the saved book and decision at the recorded boundary. It does not enable sending. For `BLOCKED`, use `reason` and, when available, `blocked_check` to locate the missing proof. Keep the launch record, private state, input suffix, approval receipts and account evidence. An unclean disconnect cannot supply a clean pause or a restart grant.

**Partial executions.** In the supported [shared purchase case](../../plans/2.5.0/evidence/engine/10-settlement.md), keep every native execution and its fee, including trades before the pause. A remainder cancellation must match the cumulative execution and release of unused cash. A sibling's terminal report cannot replace a missing fill. Follow the existing separate Worker and Gateway review procedure.

## 29 December 2026 · Reserved funds on an interrupted PAPER lane

If a PAPER account is still being reconciled, open Trading Records and select the current strategy. The notice identifies the pending orders and reserved amounts for that book once the ledger has been confirmed. A sibling can show the account warning with no funds reserved in its own book. Check the original orders and fills before taking any action. The warning is separate from [Worker receipt confirmation](../../plans/2.5.0/evidence/engine/paper-book-recovery.md) and gives no restart permission.

When the same PAPER lane name points to a different account or a new generation, Trading Records returns to the first page for the new selection. Select a historical installation again if needed. An open funding panel closes on a change of lane identity.

## 29 December 2026 · Returning revoked Spot inventory

After revocation, the unused grant amount is inactive. You cannot allocate or top up from it. On the controlled account's funding page, select the book holding the asset and choose **Return holdings**. Enter the number of base units or select **Return all**. Verify the instrument, quantity and the before and after balances of both the strategy and Manual. Confirm once. If the review is stale, reload the book. If the reply is unknown, check the original operation. Never create a second return just to check whether the first one succeeded.

For a revoked `LIVE_CONTROLLED` Spot grant, the original local operator may [return settled lots](command-reference.md#returning-revoked-spot-inventory) from an inactive strategy to its own desk. Confirm the instrument, free base quantity and current revision. Resolve pending orders and unsettled balances first. If the response is missing, check the same command receipt before requesting any further movement. The destination becomes spendable only after durable acknowledgement. The grant stays revoked and the return never sells the asset. Expiry alone does not permit this action.

## Review an account after recovery

In Settings or the manual Live account view, expand **Account recovery details** when available. If the heading says **Recovery covers locally known orders only**, the service checked a limited set of obligations. Review the individual entries for local orders, account history and coverage of all venue orders. An unavailable entry means the service did not supply that result. A recovery under review can still show the checks that ran.

Current account sync and the market data reader are separate indicators. A connected reader cannot establish that prices are fresh or account history is complete. Where indicated, order entry still checks current balances and positions automatically. Opening the details only reads the existing status. It cannot start or resume the account and requires no extra approval.

For an individual order, check both the execution state and the settlement label on the original contract. A filled order may still show **Settlement pending**. Reconcile any outstanding amount on the book separately. A book balance alone cannot identify the order that incurred it.

## Reading LIVE Trading Records · 29 December 2026

In the revised desktop, use **Live trading → My contracts → Live trading records**. The selected trading account limits the list. Without a selection, check the account on each prepared run. Only strategy runs offer Decisions. For account activity and links to an order's original contract, use [My orders](manual-live.md#finding-the-original-strategy-in-250-development).

The latest development source shows paid fees in each reported asset. Fees on open inventory can be included. Pending amounts appear separately. Check the partial P&L explanation if the service lacks settlement, fee valuation or other attribution. An unavailable net amount stays blank. Native amounts keep up to eight decimal places, including the smallest nonzero fee.

The visible table, performance, balances and recent fills refer to one historical Journal position. Refresh or turn the page to read a new position. Changing the selected account starts at the first page. If the grouped read fails, check the selected account and Journal availability, then refresh. An unavailable table gives no information about whether an order filled or whether funds are available. Use the original contract ledger for a specific contract. No trading approval is required for an authorized history read.

## Reconciling a later PAPER purchase

A shared managed PAPER Spot strategy may pause again after an earlier release. In the original 2.5.0 build, the supported pending case is one acknowledged buy IOC or two such buys from the same decision, with no fill at the pause. Leave the other strategies stopped. Keep all the original Journal segments, order and simulator history, Worker checkpoints, deployment and approval records. Wait for settlement and fresh account evidence before requesting another resume. A restart or an order acknowledgement cannot authorize a retry. If those records disagree, reconcile the original order. The original authorization deadline still applies.

## Recovery diagnostics

For a stopped shared PAPER strategy, select the current service and the original strategy in Trading Records. **Check recovery** explains an unverified resume or missing receipt. A `RESUME_CONFIRMATION_UNVERIFIED` result means the previous service recorded a launch attempt without a saved confirmation. Compare the original order IDs in Orders and Fills. The launch receipt cannot establish what the Worker received or whether an order was sent. The strategy remains stopped. Viewing the message does not consume a grant or resend an order.

When a stopped shared PAPER strategy reports `DURABLE_INPUT_AHEAD_OF_CHECKPOINT`, compare `input_cursor` and `observed_input_cursor`. The latter identifies recorded input. It cannot confirm delivery. `ACCEPTED_DECISION_AHEAD_OF_CHECKPOINT` indicates a newer accepted decision in the Journal. `IDLE_INPUT_SUFFIX_UNVERIFIED` means the retained range could not be checked. Keep the installation stopped and preserve the checkpoint, input suffix and Journal together. Do not copy an older image over the installation or resend an order to clear a warning.

A USD-M conditional cancellation may stop before DELETE if a parent or child lookup conflicts with previously installed execution. Preserve the original order and monitor its status. A lookup failure does not establish cancellation or permission to retry. Neither change adds an operator approval. In the [private USD-M comparison](adr/0178-partial-stop-history.md), cancellation after a partial fill ends the order. Check the remaining position, margin and wallet separately. A replayed receipt confirms the earlier request. It does not grant permission to resume sending.

If the Worker or execution Reader disconnects after a shared PAPER pause, a placement still waiting for its first byte can be refused even while both reviews remain valid. Check the stopped strategy and its Journal. `RESUME_FIRST_WRITE_AUTHORITY_CHANGED` can reflect a closed connection or a changed review. Keep a confirmed `PROVEN_NOT_SENT` result distinct from uncertain delivery. Do not repeat an order based on a lost response.

After a Spot PAPER book gap, wait for a new complete snapshot from the affected feed. Reconnecting the Reader alone does not restore execution prices. A placement queued before the gap during shared restart can be refused even after prices return. Check its recorded outcome before considering a fresh decision. The gap itself requires no extra approval.

During personal recovery, `unsent_review_eligible` describes the startup check only. A later account match cannot clear inconsistent venue history. If `RESUME_ACCOUNT` returns `VENUE_RECONCILIATION_REQUIRED`, preserve the original observations and reconcile the reported difference. Keep the venue tape, its `.market-journal` companion and the account witness together. Removing an export cannot clear a prior mismatch. The CLI and account views list `recovery_conflicts` separately from `missing_evidence`. An unattributed wallet fill needs an ownership check even when the current balance agrees. Missing labels do not establish a clean history.

## Execution connection settings

The following existing process settings apply to native production execution clients. Controlled loopback tests use separate flags. No operator change is required. Avoid enabling an experimental policy on a real account based on these tests.

|Setting|Effect|
|---|---|
|`MYRMEON_EXEC_TLS_PRECONNECT`|Unset leaves Binance on fresh setup and allows Polymarket to prepare during its allowance check. An explicit `0` disables that preparation. An explicit `1` starts one unused standby and enables the [scheduling rule](adr/0077-execution-connection-scheduling.md).|
|`MYRMEON_EXEC_TLS_REUSE_WRITES`|Only `1` enables exclusive placement socket reuse. Cancellation uses a fresh connection. The default is off.|
|`MYRMEON_EXEC_TLS_REUSE_READS`|Only `1` enables the separate read cache. This option is independent of placement reuse.|

When both placement options are on, checkout tries a previously used socket, then standby, then fresh setup. A connection at least 30 seconds old or with 64 prior requests is ineligible. These are checkout limits. There is no periodic reconnect. A new connection cannot prove an earlier order failed. Keep uncertain orders under reconciliation.

## Lost Spot records in private development

Only a [controlled confirmation](adr/0076-controlled-spot-unfilled-cancellation.md) of an acknowledged, unfilled cancellation or expiry may remove its historical hold after a second complete statement. A single terminal row is insufficient. A filled or partially filled order still needs separate settlement evidence. This test creates no available account balance or management right.

In [private archive tests](adr/0075-controlled-spot-history-continuity.md), keep the independent `spot-archive` requirement with the matching order snapshot and head. A missing or conflicting part blocks verification. A historical FILLED or CANCELED row may coexist with a retained hold. Do not interpret it as available funds.

An external order may keep funds unavailable even if a historical strategy or manual request is identified in [a controlled recovery test](adr/0073-controlled-spot-origins.md). Preserve original receipts, account statements and Journal evidence. A matching client label does not establish a right to manage or cancel the order. The desktop has no import or release action for this test.

## Disputed PAPER history in 2.5 development

If the simulator rejects a trade after an order closed, preserve the trade tape, its market journal and the Service Journal together. A historical account mismatch or a missing settlement witness can keep a shared Worker paused even after a later clean statement. Keep the Gateway stopped and investigate the original execution and statement. Never edit a tape to obtain a resume approval. See [shared PAPER checks](../TESTING.md#shared-paper-and-simultaneous-orders).

## Confirming a Windows shutdown in 2.5 development

During an active shutdown, PAPER lanes with a bounded historical-order queue expose `shutdown.venue_report_queue_full` in Service status. A true value means this writer encountered a full queue while handing over at least one venue report. The producer waits to enqueue the same report. The flag stays true after draining. It gives neither the current queue depth nor permission to exit. Older builds, idle shutdown status and lanes without this queue omit the field.

Wait for **EXITED** on the original Supervisor launch before starting a replacement. **SHUTDOWN_UNCONFIRMED** requires checking its component fault records and the original process tree. A reconciled Service can still have a Reader or Worker whose exit is unconfirmed. Keep the lane's economic files and stop evidence. After restart, an inherited emergency STOP remains binding. Never substitute a maintenance request or use an old STOP as the current writer's drain receipt.

## Scoped STOP and order recovery in 2.5 development

For a controlled Spot history conflict, keep the lane stopped. Preserve both the status-side `spot-orders.json` and the STOP-side `spot-orders-head` with the Journal. The [version 2 reader](adr/0069-controlled-spot-terminal-facts.md) can migrate an empty legacy terminal list. Older records with closed IDs alone require independent investigation. Never delete either file to clear a conflict. A second open-order list can expose a change during collection even when wallet totals agree. Preserve any available response evidence and investigate the order identities before considering a fresh review. The continuity files do not archive both responses.

In the [shared PAPER experiment](adr/0068-shared-paper-restart.md), other installations must have completed their own STOP before one target can pause. The target needs separate Worker and Gateway approvals for a specific new owner. A successful launch receipt can be historical. Check the current session, send control and first accepted decision. Preserve the original STOP files, simulator tape, companion market journal and checkpoints. If a venue terminal is missing for a submitted order, keep execution stopped even when balances match. This private procedure has no LIVE or installed desktop entry.

For simulated PAPER, `paper_stream_claimed=true` in the Service ready record means the connected Journal session owns the stream. If startup reports `PAPER_STREAM_WRITER_PRESENT`, check the existing Service using the same database and risk domain. Let that owner stop normally before retrying. Give independent simulations distinct streams and tape files. Their account labels may match. Readers remain available. The claim ends with the database session. Stopping a Service does not discard its history.

A shared version 2 PAPER pause with both completed orders and risk refusals can report `paper_mixed_coverage=true`. Every venue order needs its own terminal. Each refused order must have its own pre-write refusal and released reservation. Review the full order list and independent account statement before a fresh launch. Keep an interrupted owner stopped unless the ordinary pause and approval requirements are met.

A successful shared PAPER resume authorizes one reviewed target in that writer session. If a response is lost, repeat the identical request with its original command ID to retrieve the receipt. A different request can report `SHARED_PAPER_RESTART_SCOPE_LOCKED`. The rejected command does not consume the competing approvals. Account STOP remains available.

When all orders were refused by risk before transport, a version 2 shared pause can show `paper_unsent_coverage=true` with `terminal_witnesses=0` and `paper_terminal_coverage=false`. Check the original refusals and releases, the empty trade tape, companion log and independent account statement. A fresh review can launch one paused strategy for new input. Keep unknown outcomes stopped. An emergency STOP or an empty tape alone cannot qualify.

The private [pending IOC procedure](adr/0071-shared-paper-pending-ioc.md) applies only to a deterministic local PAPER installation. A PAUSED status can coexist with a reservation. Inspect open orders, the original order reference and the settlement evidence separately. Never treat the simulator's fill alone as permission to sell. Both replacement owners must be accounted for. Preserve the earlier statement even if a newer one matches. Missing or contradictory settlement evidence prevents activation. An emergency STOP still cannot be converted to a pause.

For [two acknowledged orders](adr/0074-shared-paper-pair.md), use the private version 4 request pair. Both orders must come from one accepted decision. Keep the other installations stopped. Verify both original order IDs, fills and terminals, including any recovered from the tape. Preserve the complete settlement digest for the two new approvals. A partial delivery or an earlier account mismatch must leave the Worker paused.

The book-specific desktop STOP checks the original contract generation and sends its current target digest. Keep the original receipt and refresh that same contract after a lost response. A bare command-line strategy tag stops its current owner and may affect a replacement. Avoid using a bare tag to retry a reviewed contract STOP. A degraded acknowledgement leaves persistence unconfirmed. Check both the strategy restriction and open orders. A durable scoped STOP alone cannot confirm Worker exit or settle a venue order.

After a writer interruption, `CANCEL_HISTORY_UNVERIFIED` means the previous request may have reached the venue. Preserve order references and trade history. A missing order or unavailable trade page cannot release the reservation. Keep observing the original order. An OPEN observation alone cannot authorize another cancellation. In 2.5.0 development this also applies to strategy maker, conditional and list orders on Spot, resting and algorithmic USD-M orders and resting prediction orders. Use the original parent reference for lists and triggers. A new review cannot clear missing delivery history. A reservation with this status also cannot support a [contract handoff or the sibling exemption for a revoked desk return](adr/0162-capital-cancel-history.md). Wait for the original order to reconcile before asking for a new capital review. See [native cancellation recovery](adr/0161-native-cancel-tails.md) and [scoped STOP](adr/0036-scoped-stop-identity.md).

## Lane setup

Use [public series](interval-series.md) for unprivileged Shadow and isolated Paper. A [fixed-clock plan](interval.md) cannot grant sending authority. A controlled or Live lane requires its own Service, explicit approval, pinned bindings and recovery checks.

This release requires a [fresh account profile and empty Journal](live-account-upgrades.md). Before reinitializing, stop previous writers and verify actual exchange balances, obligations, orders and positions. Preserve the previous files offline. Review [execution protection](execution-protection.md) for position limits, account observations and STOP reporting.

Complete [installation](../INSTALL.md) once. Use the same private Windows profile when preparing, inspecting or running a lane. In each operator terminal set the verified installation path, external configuration and data paths, and dedicated CPython environment from the installation guide.

For personal contracts use [Manual Live](manual-live.md) in the standard desktop. Agent Live order requests use `propose_contract` and require your confirmation. Do not pass a personal control file to the Agent host. A separate Windows profile is optional.

## Reviewing claim settlement in development

When a verified receipt arrives late, compare its block and log position with the recorded acquisitions and disposals. A block time alone cannot settle a tie. The updated reader can restore a proved purchase before intact lots. If previously consumed costs would change, a receipt conflicts, or an old redemption lacks a verifiable scope, keep the affected obligations under reconciliation. Preserve the original Journal and receipt evidence. See [claim execution order](adr/0032-claim-execution-order.md) for the compatibility limits.

## Reviewing limits and transferred positions in development

Check the wallet scope separately from the account limits. A zero account order count blocks new orders. The Task turnover limit measures cumulative traded notional independently of principal. Leaving it blank omits this limit. Zero prevents positive turnover. A registered claim has its own fee rule. A lower fee ceiling can prevent placement.

After a position transfer, check the source and recipient together. A transfer can change each book's marked inventory without changing the account total. The recipient can hold inventory before receiving principal. Wait for a current bid on newly added markets. An unavailable valuation is a reason to check route identity and fresh prices. A missing historical transfer price cannot be recovered by substituting today's bid.

For perpetual strategies, `REALIZED_PNL` includes gross closes on all owned symbols and sides, even after the position becomes flat. Fees and funding are reported separately. The performance view also shows the net result. See [transfer accounting](adr/0029-transfer-accounting.md) and [limit evidence](adr/0030-limit-evidence.md).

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

In the 2.5 development build, preparing a lane with an existing account witness sets `recovery.account_witness_digest_format` to `RAW_BYTES_V1`. Even a line ending change invalidates the reviewed pin. Preserve the exact original file and configuration. Existing untagged Service pins retain canonical JSON verification. A path reserved for later evidence carries no proof by itself. See [ADR 0024](adr/0024-recovery-proof.md).

In the recovery snapshot, `polymarket_markets.watch_capacity` reports the registered count at startup. Check `static_only`, `within_limit` and the named limits independently of the market mapping status. A static-only observer is limited to 32 claims. The combined limit is 576. Expired flat claims can skip balance reads while their identities remain registered. A pending installation keeps the full set under observation. Do not erase registrations or raise the Journal event ceiling to work around an observer limit. [ADR 0026](adr/0026-recovery-capacity.md) explains the independent checks.

For a native account, compare the witness cutoff with `account_history_floor_ns` in the recovery snapshot. Even an order without fills can make an older history insufficient. The field `prior_durable_logical_ns` also includes the time that the Service recorded a correction. A later local recording time alone does not invalidate the same evidence. Preserve the reviewed file and investigate missing history, a changed account or an incomplete range. A conflicting client listed in `monitor_quarantine` cannot resolve itself with one more point lookup. Preserve its original ID and reserve, investigate all competing claims, then obtain fresh recovery evidence. Do not resubmit the order. A controlled in-process recheck keeps the gateway stopped. See [ADR 0025](adr/0025-order-identity.md).

When STATUS shows `recovery_basis=PERSONAL_LIABILITY_ONLY`, the Service has assessed the original liabilities under its narrow personal policy. Check `economic_restore_complete` for persistence and `current_resources_required` for the continuing resource requirement. The Agent reports `CURRENT_RESOURCES_REQUIRED`. The recovery proof lists local order coverage, account history and reverse inventory independently. Check current wallet evidence and STOP before considering an authorized action. A fresh balance does not resolve a missing order.

In the 2.5 development Service, `PENDING_ORDER_INSTALL` in `witness_differences` indicates an accepted order whose installation is missing from the verified Journal. Keep the lane stopped and preserve its original decision receipt, reserved funds, Journal and venue history. Inspect `pending_installations` and the original order identity. A matching account total cannot release the funds. Do not place a replacement. For a shared PAPER Spot purchase, a separately held quote fee continues to reduce spendable funds until the matching fee record resolves it. See [ADR 0189](adr/0189-shared-reservation-recovery.md).

The startup decision appears in `service-status.recovery.json` when restoration is required. Economic restore, an economic recovery approval, generation-specific send approval and a parent STOP are separate controls. When configured, `recover --lane DIR` uses the only eligible economic recovery approval in the configured store. Select an explicit `--approval` only when a reference is needed to distinguish approvals. It leaves the persisted lane STOP in force. Desktop Manual-funded contracts require a fresh contract review and cannot use the following release. For a separately approved strategy eligible for generation-specific reauthorization use the native Control `start-recovered-paper` command with the scope-specific approval file and strategy. A Live restart cannot reuse a time-limited static grant or derive a Worker from a recovered allocation. A future-looking expiry after a clock correction is insufficient. Reconcile the original orders and positions before any new review. A durable parent STOP bars reauthorization. [Recovery policy](capabilities/Modes-and-operations.md#stop-restore-and-financial-responsibility)

In the 2.5 development build, a registered owner can use [account emergency STOP](../desktop/README.md#25-development-behavior) in Settings or Manual Live without a contract. Check the specific account first. Preserve the original command, current writer and boot identity. Emergency STOP takes precedence over maintenance. A previous maintenance receipt cannot release it. A timeout leaves the outcome unconfirmed. A stopped gateway may still have reports pending. Check the [shutdown and Journal diagnostics](capabilities/Modes-and-operations.md#25-development-diagnostics) before reporting a clean exit. A refused request and an active drain are separate states.

A cancellation with missing executions retains its reserve. If the same native order later has a contradictory terminal reason or quantity, preserve the Journal and both observations. Check the original client ID, venue ID, every booked trade, fees and the account comparison. A [terminal dispute](adr/0027-terminal-evidence.md) remains restricted across restart even if the later executions fill the numerical gap. Do not submit a replacement, edit the state file, downgrade the reader or treat a zero balance as settlement. The development reader has no automatic dispute clearance.

After a failed history or receipt lookup, keep the original order under observation. A new monitor in the same process can still require the higher signed total, triggered child or finalized transaction seen at startup. A restart must obtain fresh evidence. A smaller total or an empty page cannot establish that an earlier fill disappeared.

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

After a successful initial startup, the Supervisor can restart these children on an abnormal exit. Each component has its own budget for the lifetime of the Supervisor. Defaults are three attempts and a one-second initial delay. Allowed ranges are 1 to 16 attempts and 200 to 60000 ms. Delays double up to 60 seconds. A clean exit does not request a restart. The Journal and simulated venue must remain healthy. A replacement Worker or Reader waits for Service readiness. STOP evidence, an active shutdown for this launch or a changed child configuration cancels pending restarts. A readiness timeout leaves the process under observation without spawning a duplicate.

Read the component PID, restart_state and restart_attempts in supervisor-report.json. PROCESS_READY means the new PID reported readiness. Always check Service send_control, durable recovery, open orders and account evidence separately. EXHAUSTED, CONFIG_CHANGED or READINESS_TIMEOUT requires operator investigation. The Supervisor issues no recovery grant, cannot clear a STOP and does not rewrite witness or attempt files. For eligible rolling lanes a surviving Service can [reattach the original Worker](interval-series.md#worker-only-recovery). Other lanes retain their original installation rules. Do not kill a healthy economic owner or remove attempt records to force a reinstallation.

In the 2.5 development build, a Worker without verified final completion reports unexpected input loss and an unclean checkpoint. Supervisor checks the authenticated current Service before starting a replacement. A stopped strategy or a consumed single-execution strategy is ineligible. A refused shutdown request alone does not discard a deferred Reader. The Reader still requires the reviewed configuration, original live Service identity and no STOP.

This policy covers native product lanes. It does not wrap standalone research jobs or restart the Supervisor after OS shutdown. Keep using the normal STOP and shutdown procedure.
