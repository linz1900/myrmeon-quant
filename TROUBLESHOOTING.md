# Troubleshooting Myrmeon

## When an order result is unknown

| Observation | Meaning and next action |
| --- | --- |
| Exchange data valid, local Service unavailable | Check the original PostgreSQL instance, the local process and the current status query separately. Refreshing data cannot restart a stopped gateway. |
| Service running, history pending | Look up the original request ID. Its maximum remaining debit and fees stay reserved. Do not create another ID for the same intent. |
| An independent request is refused | Read the request reason. Check the actual spendable balance after holds, needed inventory, price crossing, grant, STOP and the age of the latest observation. A token-specific discrepancy can affect that token while cash remains usable elsewhere. |
| The history service is unavailable | A scoped restart can publish readiness before trade pages arrive after both original lookups miss. The monitor retries. A direct identity read or a required current wallet comparison may still take time. |
| A finalized receipt contradicts the booking | Keep the original records and seek reconciliation. A proved uncovered debit can affect shared funds. Refreshing the display cannot settle the contradiction. |

A local acknowledgement establishes acceptance at that stage. It does not prove a fill. See [order entry](docs/manual-live.md) and [the local service guide](docs/lane-operations.md).

## A stopped PAPER strategy still has an earlier pause · 29 December 2026

After an interrupted resume, `strategy-status` can show the old pause alongside `STOPPED`. Its proof belongs to the previous Worker. A pending resume reports `clean_completion` and `cross_service_restore_allowed` as false, with null `final_stop_proof_digest` and `final_stop_states`. Keep the strategy stopped and preserve the journal and Worker files. A restored balance or a receipt alone does not establish a clean exit.

## Individual books pass but the portfolio fails

Check [member order and shared funding](LOCAL-CASH.md), calendar coverage at every delivery and clock, and the combined 512-decision limit. Reinspect the selection if any receipt was withdrawn or revised. Never merge separate wallet results to bypass a refusal.

## A delivery clock was refused

Keep the [original market selection](LOCAL-CASH.md#settle-pending-trades-after-a-replay), its scope, the previous result digest and every distinct successful clock in order. Check for a queued arrival, a missing pending obligation, an expired calendar or a time reversal. An immediate spot fill has no dated delivery. A lost reply can be recomputed from the last known result. Never add a quote to force a delivery.

## A registered book is visible but cannot run a strategy

Use the normalized receipt and its current revision in the [operator procedure](LOCAL-CASH.md#run-a-strategy-on-a-registered-order-book). Check the source alias, symbol convention, size and price units, explicit visibility, sequence continuity and strategy profile. Recheck after a library restore or a Replay change. Never copy rows into the reference to bypass validation.

On the controlled flat USD-M fixture, check the original Worker PID against the durable strategy stop before attributing an EOF to a replacement. A blocked original Supervisor and an exit code of 1 remain an abnormal shutdown even when subsequent account reads agree.

## A controlled USD-M restart reports external trades

`USD_M_EXTERNAL_ORDER` identifies a symbol and native order number with no verified local binding. Keep the wallet stopped and preserve the original order, trade and funding evidence. `USD_M_HISTORY_UNVERIFIED` indicates that the bounded comparison failed or the account lies outside its supported shape. Review `usdm_history` and the separate account differences. A zero current open-order count does not clear historical liabilities. See the [local reproduction](TESTING.md#controlled-usd-m-history-comparison).

## The original PAPER directory and database are unavailable

Keep the account frozen. In the controlled [custody check](TESTING.md#recover-a-frozen-paper-history), supply the digest captured before loss through the independent parent. A partial record, conflicting review, stale receipt or changed fee prevents reconstruction. Preserve a partially imported database and use a new empty target for a separately verified run. A successful report covers only the recorded prefix. It cannot restart the strategy.

## A paused simulation lost its Journal

Normal reopen rejects a different cluster, including one with identical events. Only the [controlled replacement test](TESTING.md#replace-a-paused-paper-journal) can rebuild an empty disposable target using the original paused files and an independent archive. Keep a partially initialized target isolated even when it has zero rows. Preserve any unpublished boundary. Do not remove it or manufacture a pause. After successful replacement, obtain new fixture reviews against the latest economic state. A settlement clock makes an earlier resume pair stale.

## Prediction trade and event indexes disagree

In controlled recovery, inspect `wallet_fill_history.chain_check`. A nonzero `missing_from_trades` counts verified receipt fills whose order and transaction were absent from the trade list. A nonzero `missing_from_logs` counts verified fills absent from the log query inside its block range. Preserve the block range, hash, transaction and log index. Keep the Service stopped. Neither field instructs you to place an order or adjust a balance.

`WALLET_FILL_INDEX_DISAGREEMENT` can block an otherwise intact account. An unstable log set, conflicting quantity or missing receipt produces `WALLET_FILL_HISTORY_UNVERIFIED` instead. No verified count follows from that result. Even `MATCHED` applies only to the recorded range and registered routes.

## No working orders, but prediction recovery stays blocked

Read `wallet_fill_history` alongside `wallet_open_inventory`. `EXTERNAL_WALLET_FILL_UNRESOLVED` identifies an unmatched finalized execution. Keep the account stopped and preserve the original Journal, native order ID, transaction and log index for attribution. A zero working-order count is consistent with an unmatched fill.

`WALLET_FILL_HISTORY_UNVERIFIED` means the comparison failed. Check history availability, page boundaries, receipt finality and conflicts with local fills. A failed query cannot establish zero fills. Under a pending local lookup, classification also remains unverified. A successful personal recheck retains `startup_wallet_fill_history`. The scope covers registered conditions only.

## Controlled prediction recovery reports an extra order

Check `wallet_open_inventory` in the recovery report. `EXTERNAL_WALLET_ORDER_UNRESOLVED` means the wallet returned a working ID outside the proven set. Preserve the original order, Journal prefix and independent records. Keep the account stopped. Matching price and quantity cannot identify the owner.

`UNVERIFIED` with a null external count means the order identities or the wallet pages did not support a comparison. Inspect the liability issues and any rate limit before collecting fresh evidence. A zero `recorded_external_order_count` alone tells you nothing about the wallet. After a successful personal recheck, compare `startup_wallet_open_inventory` with the current observation. Neither grants permission to send.

## A stopped PAPER strategy shows a pending receipt

Inspect the strategy's `receipt_recovery` field. `PENDING_REFUSAL_ORIGINAL_REQUIRED` means the saved proposal and the next rejection frame agree on the decision key. Independent proof of the original proposal is missing. `PENDING_RECEIPT_SUFFIX_UNVERIFIED` means the retained input history is incomplete or cannot be verified. Preserve the original directory and Journal. Leave the strategy stopped. Neither result establishes delivery or authorizes a retry. Absence of the field alone does not prove a clean pause.

## Contract history asks for a fresh read

When the Journal changes between pages or the original receipt no longer matches, the desktop hides the unverified page. Select **Refresh history**. Check the account and contract version before opening **Fills** again. If verification still fails, keep the original order ID and review the account records. No order action is required to reload history.

## A strategy order has no verified contract status

Check the account, instrument and contract version recorded in **My orders**. A missing or ambiguous receipt can prevent status verification. Check **My contracts** and the account records. If the page changed, return to the first page. An incomplete index cannot establish that all orders have closed.

## Funding payments offset but the wallet is disputed

Compare the original payment IDs, settlement times, instruments, currency, owners and amounts with a complete statement through the recovery cutoff. A new poll alone cannot clear a disputed statement. Preserve the original history. Wait for fresh independent evidence before relying on net performance.

## A Worker checkpoint exceeds the durable input head

If `CHECKPOINT_SUFFIX_UNAVAILABLE` or a suffix fence appears, keep the strategy stopped. Preserve the private checkpoint, ordered input segments, cursor metadata, Journal and approval records. A saved refusal does not prove that the Worker received it. For the scope and expected evidence see [pending refusal recovery](../plans/2.5.0/evidence/engine/durable-pending-refusals.md).

## A perpetual backtest now admits fewer orders

Inspect `simulation_assumptions.perp`. Older builds ignored `domain.perp`. Verify both margin rates against the intended policy and rerun the same inputs. If both locations are supplied, keep them identical. Resolve any contract size or unit discrepancy with the instrument definition before using the data. Keep the original report for comparison.

## Redemption reverted after paying gas

When `REVERTED_REDEMPTION_FEE_UNATTRIBUTED` appears, preserve the original Journal and wallet evidence. Compare the transaction, finalized block hash, wallet, payer and `fee_wei` in `financial_reconciliation.reverted_fees`. The status summary shows at most 32 receipts. The count covers the entire account. The book still shows the previously posted balance. Treat the fee and net profit as unresolved.

Keep the affected account stopped. A repeated receipt will not clear the fee or a prior reservation. This build has no automatic allocation or release. Do not resubmit the transaction to recover a balance. See [ADR 0134](docs/adr/0134-reverted-redemption-fees.md) for compatibility limits.

## Perpetual net profit is unavailable

A `PARTIAL` result with `PERP_ACCOUNT_RECONCILIATION_PENDING` means an account observation is unresolved. Review the statement cutoff, known payment IDs, strategy ownership, fees, balances and positions. Compare the same time range across sources. A matching wallet total can conceal offsetting payments to different strategies. Retain earlier records and seek a complete statement. Replacing a payment with a new ID or entering an estimated rate can misstate profit. The [funding history rule](docs/adr/0133-perpetual-funding-coverage.md) explains why the next native window may be refused.

## A local instrument is missing or a run was refused

Check the [local catalog](LOCAL-CASH.md#local-market-catalog), venue and listing ID. A module on disk does not create an entry. Reload after a catalog change. If a selection is stale, review the new data and scope before choosing another run. `FEE_UNAVAILABLE` or `DELIVERY_UNAVAILABLE` can leave historical data visible. Supply the missing rule or date coverage before simulation.

A stopped shared PAPER recovery can report three venue terminals and one proven unsent order. The fourth order has no venue acknowledgement. Preserve the Journal, original approvals and Worker state. `RESUME_PAUSED_OWNER_REQUIRED` still requires a genuine paused owner.

## Shared PAPER placement still waiting

`RESUME_FIRST_WRITE_PENDING` means an earlier order still has an open obligation. `RESUME_UNSENT_COMMIT_PENDING` means the Service lacks a confirmed terminal sequence for the earlier attempt. Check the original order, Journal confirmation and stopped-owner diagnostics. A database row alone cannot establish what the Service has confirmed. Do not replay the order or reuse its client ID. A later eligible market event can produce a new proposal after confirmation. A changed Worker checkpoint or withdrawn approval blocks the release. Keep the stopped evidence intact. See the [controlled cases](../plans/2.5.0/evidence/engine/zero-prefix.md).

## Missing receipt after a later desk allocation

In the [controlled Spot comparison](../plans/2.5.0/evidence/engine/late-manual.md), a second desk bid can share the first bid's terms. A placement accepted by the local peer may still lack a retained ACK. Keep it external and its hold in place. A matching client tag cannot release that hold. A refusal after a previously retained receipt disappears requires the original independent evidence. Keep the observer stopped and never resend the order.

For a local stream that waits after the final book, [close the input pipe](LOCAL-CASH.md#stream-a-private-ordinary-cash-run) before reading its last report. A prematurely closed pipe preserves earlier prefixes only. An [offline audit](LOCAL-CASH.md#audit-a-retained-cash-cut) can exit 0 with RECEIPTS_PENDING. Keep the held funds reserved. Do not use its result as a cursor or append a predicted release.

## Outstanding first quote fee in the managed test

In the [controlled first-fee case](TESTING.md#managed-paper-first-fee), STOPPED can coexist with the original sealed pause. Compare t3's pending hold, both native records and the Journal debit before retrying. The first replacement evaluates terminal coverage before the charge and must not grant a lease. A missing terminal, changed account page or unverified debit must stay blocked. An explicit wallet-only retry can record a fresh balance after the debit. A retry with the debit ID as the settlement proof is refused even with a matching approval pair. Preserve all evidence and start a new isolated case if the original inputs cannot be verified. Do not edit the original pause, marks or approvals.

## Controlled first-fee history

A default Core cannot recover a [private fee experiment](TESTING.md#first-quote-fee-on-a-paper-buy). Keep that history isolated with its test feature, original native reports and sealed image. An unresolved quote fee can leave a terminal buy in recovery obligations even if the order itself holds no funds. Preserve the corresponding terminal, fee page and wallet cutoff. Do not interpret zero as permission to release the hold or edit the original execution.

## Private PAPER control mismatch

For the [three-Worker comparison](TESTING.md#compare-the-three-managed-workers), keep the built-in snapshot option separate from observer and callback flags. A direct reference cannot verify an initial no-order. Use the same program's fresh `--idle-first` control with `--after-no-order approved --idle-reference`. If verification fails, preserve the original reference and log. Do not edit the digest, reuse approvals or restart a strategy to make a comparison pass.

## Rust callback or reference rejected in the controlled comparison

Check the [recorded Windows executable](../plans/2.5.0/evidence/engine/rust-fills.md), the temporary profile, the selected program and the reference file from the same language. A rebuild can change the binary identity. Preserve the prior evidence and review a new build separately. Do not substitute a Python file, edit approval records or change the stored digest to force a match.

## Two missing callback positions in the interleaved test

Inspect the [seven-row interval](../plans/2.5.0/evidence/engine/interleaved.md) before diagnosing a dropped callback. In this controlled case only, two consecutive positions are the stopped sibling's first fill and terminal. Verify both original events, the two matching headers, the scoped STOP and the owner's ledger. Count three owned fills and two terminals. A missing header, wrong owner or reordering must block recovery. Keep the original files and approvals. Never renumber events to make the positions contiguous.

## A balanced PAPER statement fails the controlled fee check

The [fee confirmation experiment](TESTING.md#confirm-an-existing-fee-after-a-managed-pause) checks trade identity as well as cash. For `controlled PAPER fee confirmation history mismatch`, retain the original statement and its raw-byte pin. Compare both copies of the t3 row with the original native trade, including order IDs, owner, timestamp, fee asset and signed amount. A missing row or the equally priced t2 trade must stop recovery. Preserve the original pause, STOP files and approval records. Never edit an existing installation to clear this error. Only the private experiment uses this diagnostic.

## The partial-fill test stops before a fresh decision

In the [controlled shared PAPER probe](TESTING.md#native-partial-fills-on-a-paused-worker), a clean settlement proof alone cannot establish a current execution book. For `RESUME_FRESH_EXECUTION_SOURCE_REQUIRED`, verify the local Reader is connected, its new depth is uncrossed and the execution image has advanced after the refusal checks. Keep the gateway stopped on failure. The test publishes a fresh local update and checks the trade prefix before requesting a launch. Do not extend the deadline, rewrite a saved image or replay a grant to clear this reason.

A completed first purchase has two trade rows and one terminal in the partial profile. Count the sibling separately. Missing native IDs, incorrect cumulative quantity or unexpected order ownership invalidate this test. Preserve the original files and failed log. The [ordinary paused policy](docs/adr/0105-paused-python-event-delivery.md) has different evidence requirements.

## An order is frozen or a reported session stays pending

In the [delayed-fee example](LOCAL-CASH.md#confirm-or-correct-a-fee-after-execution), compare the order's `fee_state` with the original execution and the ledger's free, reserved and settlement_due amounts. An estimate of zero still needs a first report. A quote debit can consume available cash and leave a shortfall. Pending sale proceeds may offset it in the valuation while remaining unavailable for orders. A zero total can therefore coexist with debt. A FROZEN arrival stays terminal after the shortfall clears.

Use the correct mode's delivery ID and the last report ID when applying a correction. Supply the full observed replacement. Reusing an ID with a different amount or citing an older predecessor invalidates the input. Keep the original history. Never invent a zero report to finish a run.

## A private fill-policy test remains paused

The [paused Python test](TESTING.md#paused-python-fill-policy) requires the original event subscription and identical staged callback, SDK and host bytes. A changed callback can produce `RESUME_ARTIFACT_UNSUPPORTED` before admission. A missing intermediate terminal in a later sealed candidate can produce `SHARED_PAPER_CANDIDATE_CHECKPOINT_MISMATCH` even if both fills are present. Preserve the original checkpoint, attempt, Journal and command replies. Keep the account stopped. Use a new disposable installation for another test. Do not reissue approval to bypass a missing history item. There is no general external strategy resume option in the ordinary Service.

## A paused PAPER strategy has an unverifiable input history

`RESUME_PAUSED_INPUT_HISTORY_UNVERIFIED` means that the original file no longer verifies against its final-stop proof or lacks complete market history. Keep the strategy paused. Preserve the original private state, final-stop proof, registry, Journal and installation. Check the reader version and installation identity before further review. Replacing counters with zero, copying another strategy's checkpoint or issuing a new approval cannot establish the missing history. Ordinary historical inspection can still work. `RESUME_OBSERVER_CONTRACT_CHANGED` indicates an incompatible controlled test enrollment. Never use an experimental file to resume an ordinary installation. See [paused input continuity](docs/adr/0104-paused-input-continuity.md).

## A restored strategy sees an old callback position

Compare the source Journal sequence and epoch with the last observation in the saved strategy state. An identical last event can be retried. An older sequence, an earlier epoch or a different event at the same position indicates a conflict. Keep the owner stopped and preserve both records. A newer Service epoch alone cannot reset the observation sequence. For the [private qualification harness](TESTING.md#paused-worker-progress-by-journal-position), a read after an interrupted save requires the original preparation. Never derive an expected digest from the replacement file itself.

## Paused PAPER stayed stopped after a launch reply

`RESUME_LAUNCHED` records an attempt. Check the current strategy stage, Worker session, gateway stop and approval usage before interpreting a repeated reply. A stored `resume_verified` entry identifies the checked image and economic head. It grants no trading rights.

Keep the original registry, Journal, pause proof, sibling evidence and candidate files together for inspection. `CATCH_UP_REPORT_REQUIRED` means the Service has no eligible report for that submission. `RESUME_VERIFIED_FILE_CHANGED` means the final file check failed or could not read the expected image. Leave the owner stopped. Do not edit the registry, reuse spent approvals or copy a historical pause onto the interrupted candidate. The [controlled interruption examples](../plans/2.5.0/evidence/engine/overlap.md) use disposable data only.

## A local report shows assets that cannot be spent

In the [private dated delivery experiment](../plans/2.5.0/evidence/engine/delivery.md#joint-postings), a receivable changes economic exposure at trade time. The free balance only changes for that receipt at its verified value date. Check the session, next delivery cut and original trade identity. A missing or stale mark leaves a partial valuation. Never credit pending assets, clear settlement debt or substitute a unit exchange rate to make the report balance.

For reference inputs, [check the session status](LOCAL-CASH.md#observe-a-dated-market-without-an-account). After a halt or overnight closure a new eligible book is required. Submitting a delayed old snapshot with a recent receipt time cannot refresh its original deadline.

In a [covered session](LOCAL-CASH.md#match-a-funded-session), PENDING means the input ended with an arrival or delivery outstanding. Inspect the queue and value dates. Preserve the original for comparison. A longer tape needs its own new run and pin. A null portfolio total indicates incomplete valuation even when the obligations cleared.

If a historical cash run rejects a later decision with PREDECESSOR_NOT_ACCEPTED after an earlier refusal, preserve the evidence. For a new comparison use [version 3](LOCAL-CASH.md#use-an-independent-target) from the original input data. Check both the financial revision and accepted receipt position. Never edit a receipt to make them equal.

A [committed cash comparison](LOCAL-CASH.md#check-recovery-of-an-interrupted-simulation) requires a consistent binding from before the interruption. If the Journal stops inside a single native report or an original commitment is missing, keep the case stopped. A retained fill alone cannot prove cancellation or release of the remaining reservation.

For [pending delivery](LOCAL-CASH.md#check-pending-shares-and-currency-delivery), compare the original input, committed end, both asset legs and archived event order. A current cash balance cannot prove a prior delivery. Stop on missing evidence, a changed history or an unrecognized experimental row.

For an [unconfirmed local delivery](LOCAL-CASH.md#diagnose-an-unconfirmed-delivery), distinguish a known database result from an unverified attempt. Do not transfer a sequence to another generation or rebuild ownership from a similar order. Unexplained account differences keep the pool stopped.

For [interrupted imports](LOCAL-CASH.md#check-an-interrupted-archive-import), never treat an empty replacement store or a shorter consistent prefix as the account's true opening. Stop if the independent custodian cannot supply the original history or if any stored event differs.

## Same schedule but refused continuation

For [private cash experiments](LOCAL-CASH.md), preserve the exact request, prior output and both trusted pins. A prefix can have identical decisions after a change to a later book while still belonging to a different dataset. Restart a changed experiment separately. Keep the original result version with its input. Never fill in a missing acknowledgement.

## Continue a synthetic cash run

Use the private [cash example](TESTING.md#verified-cash-continuation) with synthetic inputs only. Choose `BACKTEST` or `PAPER`. The command `myrmeon-replay --simulate-local-depth SHA256 [COUNT]` takes one UTF-8 JSON line on standard input. Hash the exact line without the line ending. COUNT selects the cumulative number of rows to process. Omit it for the full tape. The command writes one result on standard output. `PREFIX` means only the requested rows have settled. `COMPLETE` covers the supplied tape.

To continue, retain the original request bytes and the trusted digest of that result separately. Run `myrmeon-replay --resume-local-depth SHA256 PRIOR_SHA256 [COUNT]` with the original request on the first line and the previous result on the second. The digest of each line excludes its LF or CRLF. Keep the original mode, wallet, program order, listings and full tape. Repeating the same boundary must report zero `submissions`. The `orders` and `trades` fields cover the whole prefix. A mark at the last visible best bid does not guarantee that enough depth exists to sell the position.

On `LOCAL_CASH_REFUSED`, check both pins, the listing grid, the last book deadline, duplicate strategies, funding, and the original Journal, reports and Worker state. A request is limited to 1 MiB, 32 strategies, 512 decisions and 512 orders. A result must fit 16 MiB. Preserve the original records if verification fails. Do not repair a mismatch by changing a digest, replaying an order or switching to an external mode. This command cannot settle a lost acknowledgement or resume a Service lease.

## Shared PAPER stopped after an empty decision

For `SHARED_PAPER_DEFERRED_CHECKPOINT_MISMATCH`, retain the original pause, resumed candidate, input history and Journal receipts together. A file can lag a decision while the Worker combines saves. The Service checks the retained inputs across that interval. A changed sibling checkpoint can also block the first transport attempt. Preserve the failure and use [the controlled checks](TESTING.md#shared-write-review) only in a disposable lane.

An accepted `NO_ORDER` may precede the first placement. If the original reviews no longer agree, the Service can stop the Worker with `RESUME_FIRST_ORDER_BLOCKED`. A final writer review failure can produce `PROVEN_NOT_SENT` and `RESUME_FIRST_WRITE_AUTHORITY_CHANGED`. Preserve the original records and check the Journal and peer before taking any action. Replacing a file cannot reopen the failed writer. Use the existing STOP control and verify the acknowledgement when stopping a session. A file edit alone does not confirm that the writer has observed it. See [the review limits](docs/adr/0088-shared-paper-first-placement.md).

## Inspect a local cash book

In the private build, run [the local inspection example](TESTING.md#local-cash-depth-and-interrupted-simulation) on the synthetic fixtures. The command accepts `myrmeon-replay --inspect-local-depth SHA256` with a single UTF-8 JSON request on standard input. The hash covers the exact bytes, including whitespace. Use the [example request builder](../plans/2.5.0/harness/check_local_depth.py) for field names and encoding. This operation never opens an account. A successful response says `OBSERVE` and `REFERENCE_ONLY`. It contains no performance or authority result.

On `LOCAL_DEPTH_INSPECTION_REFUSED`, check the trusted input digest, visibility cutoff, exact source binding, revision availability and ordered depth. One request may contain at most 1 MiB and 4,096 rows from one generation and revision. Use the original input to investigate a gap. Do not renumber observations, add a trading scope or remove a conflicting row to obtain a result.

## A stopped PAPER strategy shows a pending receipt

In the private 2.5.0 build, inspect the original strategy's status. A `receipt_recovery` record with `READ_ONLY_OWNER_REQUIRED` means Core has a matching result and the Worker checkpoint still lists the proposal. Preserve the original installation, Journal, Worker files and approval records. Check the historical order and the current balances before drawing conclusions about the proposal. Do not resubmit it or delete the pending record.

`RECEIPT_EVIDENCE_UNVERIFIED` means the reader could not verify the chain. A missing field or unknown delivery cursor cannot establish delivery. A new approval pair cannot repair a missing clean pause. `RESUME_PAUSED_OWNER_REQUIRED` keeps trading stopped. See [the recovery limits](docs/adr/0086-stopped-paper-receipt-evidence.md).

The private test result `RECONCILED_READ_ONLY` belongs to an [isolated receiver](docs/adr/0101-witnessed-paper-refusal.md). It leaves the original strategy stopped. Its receipt cursor applies only to the witnessed refusal. Never copy a test resolution into a Worker profile or treat it as evidence that the original process received the frame.

## General diagnostics

If a normal desktop asks for an isolated operator profile, check the running executable and restart the desktop from the updated 2.3.0 installation. Existing windows keep their original code. For an intentionally sealed profile, use the original login and launcher. A missing Journal connection requires the saved ConfigRoot's pg.json. A stale Agent proposal requires a fresh request reference. Check Settings → Accounts for the current account and Trading Activity for its original requests; old activation receipts are history, not recovery buttons. Do not retry an uncertain order; query the original request first.

Start with actual error messages, the package manifest, principal and configured paths. [Requirements](REQUIREMENTS.md) · [Install](INSTALL.md) · [Capabilities](CAPABILITIES.md)

| Symptom | Inspect and recover |
| --- | --- |
| Python alias opens the Store or locks fail | Inspect `Get-Command py,python`, `py -0p` and x64 CPython 3.12. Use `python -m pip check`, installed versions and a separate venv if needed. For offline installs use matching wheels. |
| PowerShell refuses a launch script | Check `Get-ExecutionPolicy -List`. Verify the ZIP and script against the release manifest before asking the operator to approve unblocking the individual trusted script under the host policy. On an operator-managed host, after verification, use `Unblock-File -LiteralPath 'PATH-TO-VERIFIED-SCRIPT.ps1'` for a downloaded script. If the effective policy is Restricted and local policy permits it, run `Set-ExecutionPolicy -Scope Process -ExecutionPolicy RemoteSigned` in the same PowerShell session. Group Policy takes precedence. The product Python CLI can also be called from the selected venv. |
| A dependency or PostgreSQL cannot write temporary files | Inspect `$env:TEMP`, create and remove a small test file there as the same Windows user, and compare the directory permissions with the dedicated venv and database locations. Use a user-writable temporary directory for the authorized process. |
| Native load or DLL error | Verify Windows x64, the package hashes. Try `.\bin\myrmeon-control.exe --version`. Use the official VC runtime if the loader identifies a missing runtime DLL. |
| PostgreSQL refused or timed out | Test local endpoint with `pg_isready -h 127.0.0.1 -p PORT` and login with the intended role/database in `psql`. Inspect `pg` fields and Journal status. Native database connections use no TLS. |
| Account says the trading database is unavailable | The recovery action did not enter order submission; this does not prove there are no old orders. Start the configured database, keep the original cluster, then retry **Settings → Accounts → Connect / restore account**. Myrmeon does not auto-run a database script: a loopback `pg.json` entry is not proof it owns the cluster. Do not create an empty replacement database. |
| PostgreSQL `42501`, incompatible schema or lost prefix | Check role ownership or grants and both `myrmeon_journal` tables. Compare stream ID, durable prefix and epoch against the account. Preserve the original schema and files for recovery. |
| Native IPC port used | Inspect the configured lane port with `Get-NetTCPConnection -State Listen -LocalPort PORT`. Change all affected peer settings together when preparing a new lane. |
| Desktop blank or unavailable | Launch `scripts/Start-Myrmeon-Desktop.ps1` in PowerShell with the shared Python environment and intended external roots. Check for a missing WebView2 Runtime or bridge startup error. Compare the catalog, state root and principal with the MCP client. |
| MCP initialize or grant failure | Run `scripts/Test-Myrmeon.py` with the installed Python. The desktop executable and a successful private bridge handshake are required before MCP diagnostics. If the build changed, check the selected slot and reconnect. Check the stdio script, SDK stderr, environment and local audit. stdout is the protocol. Discover with `tools/list` and inspect `get_local_activity` for principal/scopes. |
| Native process fails to reach ready | Check startup order, writable paths, mode, scope, boot identity and matching loopback endpoint/token pairs. Compare current PID and runtime fault status rather than a stale ready file. |
| Account cannot restore after use | A normal maintenance stop stays separate from user emergency STOP. Recovery may exit the old writer only when the durable maintenance reason, auth generation, stopped gates, and Journal prefixes agree; otherwise check the named missing venue evidence. Do not delete `service-stop.json` or the archive to force it. Accounts with real fills still need authoritative venue history; a matching balance alone is not enough. |
| Connection refused or account access fails after a network change | Check [the saved proxy address, port and exchange IP allowlist](REQUIREMENTS.md#exchange-network-setup). |
| TLS, proxy or public feeds fail | Distinguish pip/download traffic from direct native WebSocket/HTTPS and local PostgreSQL. Check DNS, approved egress, trusted CA, clock, venue access and rate limits. TLS validation stays enabled on public routes. |
| Market data empty or gap | Inspect exact product, instrument, source, availability, market grant, required depth and sequence continuity. Run `get_dataset_quality` on registered history. Recover a fresh book and retain the old gap. |
| CUDA initialization fails | This package uses Candle CPU. Select CPU in the plan. A separate CUDA build needs the matching driver and toolkit. |
| Disk or path error | Check free space, local directory ownership, ACLs, file locking and paths. Use `get_storage_usage` and PostgreSQL's tools. Preview the storage maintenance command before authorized expiry. |
| Credential, unlock or venue read failure | Use the private credential window and redacted `credentials status`. Check Windows user, DPAPI store, account/revision and venue binding. Rotation of in-use accounts requires STOP and process exit. [Credentials](docs/credentials.md) |
| Terminal research result is incomplete | Read native outcome, quality, completeness flag, bounds and resource limits. Reassemble all pages before validating SHA-256. Confirm first breach, pending reports and surviving positions. |
| STOP receipt uncertain | Keep the same command ID/payload. Query `get_local_activity` and native status. Confirm durable STOP and venue/Journal responsibility. Preserve UNKNOWN orders and account ownership across recovery. |

Share only redacted timestamps, reason codes, necessary status and hashes. [Logs and retention](docs/capabilities/Modes-and-operations.md)
