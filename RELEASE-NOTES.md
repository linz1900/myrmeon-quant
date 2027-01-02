# Myrmeon Quant 2.5.1 · Windows x64

Development source adds [optional historical positions](mcp/README.md#historical-positions) to the registered Live account query. The existing grant remains necessary. No release or installation has been performed for this change.

The development MCP catalog now advertises [strategy-bound Paper stop eligibility](mcp/README.md#tool-audience). Default Parent scope, native request syntax and Quant grants remain unchanged. This is a source change only.

## Unreleased source change · MCP discovery

Tool listings expose [Agent audience metadata](mcp/README.md#tool-audience) for clients that load tools on demand. Input schemas, capability checks and approvals are unchanged. The installed 2.5.1 package does not include this update.

Designated [synchronous research tools](mcp/README.md#synchronous-research) now add a receipt to successful responses. Consumers enforcing an exact result key set must accept the new `research_receipt` field. Existing native result identities and asynchronous command formats are unchanged.

## Unreleased source change · Backtest diagnostics

Research clients can inspect [observed Backtest stages](mcp/README.md#backtest-diagnostics) without task reconciliation. The supervised worker requests bounded Replay codes and older tasks remain readable. Clients must discover the tool in the live catalogue. No new installer, version tag or desktop control is included. See [development checks](VALIDATION-BACKTEST-DIAGNOSTICS.md).

## Released 2.5.1

Research release. See [Windows validation and limitations](VALIDATION-2.5.1.md) and [migration instructions](docs/MIGRATION.md).

- Order details distinguish a refusal during admission, before gateway handoff, before the first write and at the venue when evidence is available. Unknown outcomes stay pending. Older records may lack a precise reason.
- A read-only preview, a covered cancellation with a lost reply and a Spot mark change within limits can leave independent orders eligible. Continuous Worker disconnection invalidates that session before first write.
- After restart, verified open remainders can return to partial status individually. Contract controls use their own recovery and authorization checks. See [order recovery](docs/desktop-funding.md#order-recovery-and-refusal-details).

- [MCP](mcp/README.md#tools-added-for-251) gains public recording, prepared Paper lifecycle actions and separately authorized local live reads. Settings reports the last observed client connection. Reconnect to discover new tools.

- Compare market capabilities, select a public source and manage individual recordings in Markets & feeds. For book feeds, choose a preset or enter any depth within the displayed range. The Data library shows coverage, integrity and source-specific details, with reusable settings and copyable data references.
- Stopped public recordings can be moved to Trash, restored or permanently deleted from the desktop. Only permanent deletion frees their disk space.
- Desktop language and theme controls, account state columns, strategy lists and order details use the revised layout. Existing account permissions are unchanged.
- Delayed strategy exits recheck the original risk and authorization dependencies. Independent exits can await their own journal confirmations. A separate fill or cancellation can preserve a pending order when its own funds, authorization and risk checks still pass.
- A completed contract’s exit history no longer blocks capital management when closure and ownership are proven. A new generation still needs its own review. An old desktop receipt cannot manage a successor that reused its contract name. Retirement status follows the recorded contract stop across a restart. Private capital snapshots with contract end evidence require a reader that understands version 8.
- A verified open remainder can be reviewed for cancellation again after refusal. Waiting requests show their original terms when available. A restart requires a fresh review of pending requests. Controlled previews omit unavailable actions.

## Earlier development after 2.5.0

- A separate request can enter the queue and be withdrawn without interrupting a covered order at its first write. Uncertainty about an earlier order still preserves its hold.
- The ledger verifies the original attempt before releasing a reservation for non-delivery.
- Expand the available balance to see external order principal and its fee cap when both are verified. My orders retains the original budget and currency alongside execution progress.
- A proven pre-send allowance shortage now has a specific explanation. A missing reply cannot establish a shortage. No wallet approval is issued automatically.

- An unchanged wallet refresh can now preserve a covered order while an older order is still under review. The earlier hold and fees remain reserved.
- My orders and contract details can show why an order was confirmed unsent. A cancellation failure or an uncertain delivery cannot supply that reason.

- A balance refresh that overlaps a new local hold now counts the hold without invalidating an otherwise current order. An idle strategy no longer marks every asset as changed.

- Review an additional strategy on an authorized private controlled desk from the desktop. Use My orders to check delivery. The original confirmation remains bound to its account and service.
- Use saved limits after first activation. The first ticket's individual cap stays with that ticket. Imported orders and Agent proposals refresh the account order and review lists.
- See an unresolved order again after a material change, including a late fee or a cancellation update. Dismissing a reminder preserves the order and its holds.
- See verified available cash during STOP or partial recovery. In Markets, recent price coverage counts accounts for the selected instrument. A price expires locally after at most five seconds and cannot confer trading permission.
- Choose a trading account on first use even when only one account is listed.

- Confirm a reviewed contract while another strategy keeps choosing to place no orders. A real intervening change can still require review.

- Start with the packaged example from an empty strategy list. Retry a failed list read without running the task again. Open account settings from an empty order form.
- Expired or inconsistent local balance evidence no longer shows a successful refresh.
- Verify private strategy grants against registered synthetic accounts on ordinary controlled prediction and Spot desks. Keep the service document digest separate from the credential binding for principal confirmations.

- Personal Binance Spot and registered Polymarket cash strategies can use available account funds without an initial transfer. New orders reserve what they use. Per-strategy accounting, dedicated books and outstanding holds remain intact. See [first activation](docs/desktop-funding.md#start-a-cash-strategy).
- Settings, order entry, contract review and Funds & risk use the same service balance. Missing or expired evidence shows an unavailable amount. The contract review keeps limits visible and folds verification details.
- The backtest list keeps Shadow and Paper lookups and external estimates under [Advanced tools](docs/research-workflow.md). Existing report verification requirements remain in force.

- Confirm one additional strategy on a current single-task grant without replacing the original contracts. After the first addition, keep the updated runtime for journal replay and the [new checkpoint format](docs/adr/0221-strategy-membership.md).
- Damaged receipts stay read-only. Pending review includes older pages. Individual feed bindings carry their own reception times. Custom backtests can search past the first 200 datasets and retry failed catalog reads.
- Network settings identify the public test and its latest outcome. About distinguishes the running build from a verified installation selection.

See the [seven changes and limits](docs/post-250-review.md) and [validation record](VALIDATION-2.5.0.md). The previously published 2.5.0 archive is unchanged.

# Myrmeon 2.5.0 for Windows x64

## Market data

Markets separates support from current conditions. Open Data sources to choose an instrument and start recording. Search recordings and registered imports in Data library. Coverage, integrity and eligibility for replay are separate checks.

## Orders and contracts

Review an order or strategy proposal and select **Confirm and submit**. Check individual requests in My orders and strategy progress in My contracts. Submission does not establish acceptance or a fill.

An unresolved order retains its identity and reserves. Each new request is evaluated against its own permissions and dependencies, including available funds, fees and inventory. A recovered Polymarket order missing from the index can wait for new evidence after two misses. Without a private signal, resolution may wait until recovery. Current orders remain monitored.

Expiry, early termination and revocation return eligible idle funds for reuse. Pausing retains recovery state. Existing reservations and contract limits remain effective.

## Reports and upgrades

Older runs may remain listed without a verifiable report. Rerun the backtest to generate a new report. Shadow and Paper results use the run ID. External simulation estimates use a separate, fixed input and do not represent live executions.

Before switching versions, preserve the original configuration and Journal and shut down the old service. Older builds may reject newer journal events. See [installation](INSTALL.md), [account upgrades](docs/live-account-upgrades.md) and [validation scope](VALIDATION-2.5.0.md). Isolated acceptance does not certify live trading.

## Development milestones and historical validation

## 2.5.0 Windows x64 rebuild 5

An active continuous Binance Spot strategy can submit an independently funded GTC or IOC limit buy or sale during a covered dispute, including on the same pair. A complete one-pair history can qualify. The Service verifies outstanding reservations, remaining quantities after fills, fees, account limits and possible self-trades. The writer rechecks authority before transmission. Missing evidence keeps the affected funds frozen.

See [conditions and refusal reasons](docs/controlled-execution.md#funding-during-disputed-placements). This local build keeps the 2.5.0 version, desktop executable, original ID policy and permission model. Distinguish the archive by its own checksum. No real venue, installation or publication is included.

## 2.5.0 Windows x64 rebuild 4

Identify this local build by its separate SHA-256 checksum. The program version stays at 2.5.0. Keep the three earlier archives and their records separate.

- A continuous Spot contract can sell part of an independently proven lot, including an approved transfer, while ambiguous bids remain frozen. The native history, account reserves and approval must still pass at the first write.
- Optional Binance Spot and USD-M client ranges bind confirmed strategy slots to the original account. A pinned inventory and an independent account record protect handoff. Decimal history stays readable. A candidate tag has no ownership or management authority.
- An approved shared PAPER pause supports [pinned Python and separate Rust callbacks](docs/custom-strategies.md) with a reviewed state transition. The simulated split-buy fee option can post a late debit once. An unexpected interruption cannot authorize a new order.

See [Service settings and limitations](docs/controlled-execution.md). This release changes native code and ships callback examples. It reuses the existing desktop. Verification is local and excludes production accounts, external venues, installation and publication.

## 2.5.0 Windows x64 rebuild 3

This local research build keeps version 2.5.0. Identify it by its adjacent checksum. The two earlier distributions remain separate.

- On the synthetic Binance Spot loopback adapter, an independently covered sale can proceed while two ambiguous bids stay frozen. Counted history, independent funding and inventory, current authorization, shared risk and a fresh first-write proof are required.
- Opt in with `recovery.native_client_range = true` on static Binance Spot or USD-M loopback profiles with a complete bound. Keep the prior namespace and decimal history. A tag only identifies a candidate. Unproved takeover stays blocked.
- A verified shared PAPER pause can restore the [reviewed Python or Rust fill counter](docs/custom-strategies.md#recovering-reviewed-paper-fill-history). Unreviewed code and interrupted sessions remain blocked.

See [controlled configuration and limits](docs/controlled-execution.md). There is no new LIVE permission, automatic restart authority or change to the desktop executable.

## 2.5.0 Windows x64 rebuild 2

This rebuild retains version 2.5.0. Use the SHA-256 checksum distributed beside the ZIP to distinguish it from the earlier build.

- An opted-in local PAPER Spot writer can reserve its next client ID range before exhaustion. It keeps earlier IDs and duplicate receipts valid.
- Shared PAPER strategies can recover separately after overlapping Worker exits. After Service loss, the status distinguishes a reconciled stopped book from missing evidence.
- A reviewed shared PAPER pause can account for split executions and canceled remainders with complete evidence. Existing approval and order deadlines still apply.

## 2.5.0 release changes

- A shared managed PAPER Spot strategy can now establish settlement after another pause with one acknowledged buy IOC or a pair from one decision. The [original purchase and approvals](docs/lane-operations.md#reconciling-a-later-paper-purchase) are rechecked when the Worker changes. Other strategies stay stopped. This change adds no live authorization or automatic retry.

- **My orders** now shows account orders and their owners without loading a second history view. Open [Live trading records](docs/manual-live.md#reviewing-live-records-in-250-development) from **My contracts** to read history by strategy or manual book. A linked order still opens its original contract.

- Local simulated PAPER Service and Journal now require a matching protocol. Keep the original account, namespace, lane and Journal together. A conflicting or missing assignment blocks a writer. A verified, settled PAPER strategy can be paused and reviewed again. No automatic resumption or per-order approval was added.
- Disputed Spot fills follow transferred quantities. Restore checks include fees paid in the base asset. Unproven holdings remain restricted.
- Supported covered simulations can select a volume tier from this wallet's original local executions. [Experiment details](docs/portfolio-returns.md) show native balances, internal transfer coverage, fees and historical returns by strategy, book, account and venue.
- Patched Windows writers check the selected program. A compatible PAPER component plan may follow its verified predecessor without rewriting the saved lane. A stopped controlled archive can be compared across executable changes while preserving its original economic inputs. Program rollback never restores a balance.

Use matching 2.5.0 native programs, desktop and MCP files. Keep the original account history and configuration when upgrading. New market profiles are for local research and simulation. This release does not enable online learning or grant permission to trade.

## Historical development record

The dated sections below describe earlier candidates and their test limits. Their build numbers and version strings refer to those earlier snapshots.

## 29 December 2026 UTC · Source changes after the private compilation

Recorded Spot payment disputes now check the posted fill. Installed operator commands recheck the selected program when saving consent. Performance details distinguish fees on closed units from fees paid and show signed funding where applicable. These changes have focused source checks only and are absent from the earlier 08 executables.

## 29 December 2026 UTC · Reviewed private development paths

The private source now keeps pending transfers protected on both books, checks disputed payments against their original amounts and requires renewed order evidence after maintenance handoff. Local PAPER offers a reviewed pause and resume for a supported installation. An optional closed Spot simulator can reserve a writer's order numbers. Controlled prediction placements check the specific spender or outcome operator. These changes add no real account approval step.

The Reader supports interleaved local references. The Service can run covered local wallets and inspect late cash fees. Contract history separates proven funding and paid redemptions from ambiguous amounts. Offline repair can reconstruct a later sealed copy without granting execution authority.

This development entry describes source changes. That candidate still reported 2.4.0. Installation, distribution, a global account return, unverified historical recovery and expanded external execution are outside this entry.

## 29 December 2026 · Safety fixes after Build 06

Trading Records drops stale PAPER history when the same lane name points to another account. Spot settlement retains funds when execution ordering conflicts. Restored perpetual positions are checked against installed fills. Prediction receipts with contradictory wallet movements fail reconciliation. A controlled [PAPER replacement](docs/adr/0197-paused-replacement-publication.md) can finish an interrupted publication without resuming trading.

The [Windows helper](docs/MIGRATION.md#stop-roll-back-or-uninstall) remembers which program was selected before installation and preserves changed and additional files on uninstall. Development verification covers source changes after Build 06. There is no new installable release.

## 29 December 2026 · Local execution costs

In an isolated funded simulation you can now [set adverse slippage](docs/command-reference.md#adverse-prices-in-local-replay) in listing ticks. Prices beyond the order limit stay unfilled. Fills distinguish displayed and actual prices. Earlier model selections and trading permissions are unchanged.

## 29 December 2026 · Registered wallet recovery

On a controlled registered PAPER restart, a conflicting earlier wallet record now blocks reopening even if the latest digest matches. The existing approval flow is unchanged.

## 29 December 2026 · Optimized development build 04

Funds and risk now identifies a revoked or expired grant as inactive. Its unused amount is unavailable for new allocations. Other missing information remains visible.

Trading Records now retains small paid fees in the totals. The private Return holdings workflow has been exercised through the desktop for a revoked controlled Spot book. No real trading authority changed.

## 29 December 2026 · Reserved funds on an interrupted PAPER lane

During incomplete PAPER recovery, Trading Records can show the pending order count and reserved amounts for the selected strategy book. A sibling's reserve does not carry into this view. Sending stays stopped while the account is being checked.

## 29 December 2026 · Returning revoked Spot inventory

In controlled Spot development, a local operator can return part of a settled holding from a revoked allocation to its original desk. The transfer keeps the original purchase references and costs. It places no order. Test scope covers the private command, a simulated restart and the funding preview. Select **Return holdings** on the affected book to review both balances. There is no real LIVE permission.

## Development after the second joined build · 29 December 2026

[Trading Records](docs/lane-operations.md#reading-live-trading-records--29-december-2026) preserves small fees and net amounts, separates paid fees by asset from pending amounts, and explains incomplete P&L. A stopped shared PAPER strategy can now show an unconfirmed resume under [recovery diagnostics](docs/lane-operations.md#private-recovery-diagnostics--29-december-2026). These source changes follow the last optimized window check. They grant no authority to reactivate a strategy.

## Development after RC01 · Recovery and settlement · 29 December 2026

[Account recovery details](docs/lane-operations.md#review-an-account-after-recovery) show which records were checked at recovery separately from current account sync and reader connectivity. A limited recovery stays labelled through review and STOP when reported by the current service. Original contract details retain pending settlement alongside the order state. This private development change leaves trading permissions, restart rules and order submission unchanged.

## Development after RC01 · Trading Records · 29 December 2026

The LIVE Trading Records screen now reads its balances, performance, recent fills and selected page at the same durable Journal position. Changing accounts resets pagination. A failed refresh hides the figures until a successful read. The existing read permissions and separate contract ledger are unchanged. Validation scope.

## Development after RC01 · PAPER shutdown diagnostics · 29 December 2026

[Shutdown status](docs/lane-operations.md#confirming-a-windows-shutdown-in-25-development) records whether a venue report encountered a full bounded queue during the current writer session. This optional observation does not change STOP, settlement, approval or exit requirements. It follows the first integrated post-RC01 build and is absent from that inventory.

## Development after RC01 · Shared PAPER recovery · 29 December 2026

A settled version 2 shared PAPER pause can now include both completed orders and proven risk refusals. Review [lane operations](docs/lane-operations.md) for the `paper_mixed_coverage` diagnostic. The operator still reviews one target for a new decision. A shutdown or loss of connectivity by itself does not permit trading. No LIVE permission changed.

## Development after RC01 · Simulated writers and Trading Records · 29 December 2026

Ordinary PAPER refuses a simultaneous writer to the same participating Journal stream or simulator files. Independent simulations may use equal account names. [Lane operations](docs/lane-operations.md) explains the readiness field and startup refusal. Trading Records withholds history returned for a different lane, run, account, scope or mode. Existing live authorization is unchanged. These changes have not been published.

## Shared PAPER pause after zero sends · 29 December 2026

An explicitly paused shared Spot PAPER strategy can qualify for a fresh reviewed launch after all original orders were proven unsent for risk. Recovery checks the original Journal, released amounts, empty simulated trade history and external account statement. The existing approvals and stopped sibling requirements still apply. [Recovery guidance](docs/lane-operations.md) describes the new diagnostic.

## Shared wallet checks and interrupted orders · 29 December 2026

The 2.5 development Service now reports incomplete recovery when an order was accepted but its installation is missing. The PAPER Spot wallet projection includes separately recorded closing fees when checking another strategy's capacity. Existing authorization steps and persisted records are unchanged. See [recovery guidance](docs/lane-operations.md) for the operator checks.

## Local cash receipt review · 29 December 2026

[Offline review](LOCAL-CASH.md#review-one-missing-simulator-acceptance) now refuses a changed earlier placement or a mismatched final observation even when the final acceptance is missing. Existing command syntax and approval requirements are unchanged. Verified on a private debug build.

## Interrupted PAPER resumes · 29 December 2026

Current strategy status no longer attributes the previous Worker's clean exit to a pending replacement. The [earlier pause](TROUBLESHOOTING.md#a-stopped-paper-strategy-still-has-an-earlier-pause--29-december-2026) remains available for comparison. No new approval step. This change is in development source and has not been packaged.

## Open an original perpetual order from contract history · 29 December 2026

For an additional fixed USD-M strategy, open [Order history](desktop/README.md#perpetual-order-history) under My contracts. A verified receipt links to a read-only order, margin movements, fees and realized results. An outdated ledger prompts a refresh. When the Journal advances during a switch to Fills or Decisions, refresh verifies that section again without sending an order. This development change adds no trading approval or manual order capability.

## Reuse registered Spot data and strategies · 29 December 2026

In [Custom backtests](desktop/README.md#registered-spot-inputs), select a local Spot dataset with a checksum, a matching single-source version and a simulation target. Changing the input clears the selected version. `list_datasets` can include a registered local `sha256`. Existing permissions, submission recovery and prediction coverage checks are unchanged. Verified in a private optimized desktop copy.

## Outcome inspection · 29 December 2026

CTF resolution now checks both collection IDs at the finalized block. Missing negative-risk metadata or a mismatched token prevents inspection. PositionManager checks both outcomes before reporting an unresolved result. No new operator approval.

## Outcome settlement inside PAPER Replay · 29 December 2026

[Local claim research](docs/research-workflow.md) can settle remaining shares at the end of a PAPER Replay window when the supplied observation identifies the exact outcome. Incomplete execution keeps the payment pending. Native execution and managed Service permissions are unchanged.

## Spot PAPER book recovery · 29 December 2026

A reported direct book gap now invalidates old execution prices in simulated Spot trading. The first shared placement waiting to send can be refused even if the feed recovers. No extra operator approval or change to Live execution.

## First shared PAPER placement · 29 December 2026

A resumed shared PAPER strategy now checks the original Worker and Reader connections at the first write. A detected disconnect can stop a queued placement even after a no-order decision. See [lane operations](docs/lane-operations.md). No additional approval or Live behavior change.

## Controlled partial stop history · 29 December 2026

The [private history comparison](docs/adr/0178-partial-stop-history.md) can reconcile a partially executed stop with its canceled remainder and retained operator receipt. The remaining position still requires a matching account observation. No additional approval, new Live behavior, installed update or publication.

## Private account recovery · 29 December 2026

A personal account match can no longer clear an earlier native collection conflict through the unsent exception. The Service checks the companion market journal together with the tape. The CLI, Settings and Manual Live distinguish missing evidence from known wallet or Spot conflicts. No additional operator approval. See [lane operations](docs/lane-operations.md).

## Private stopped observation and cancellation · 29 December 2026

Shared PAPER can flag a durable input newer than a checkpoint even when no proposal is pending. USD-M conditional cancellation compares previously observed execution with the signed parent and child before writing. [Operator guidance](docs/lane-operations.md) covers both outcomes. No new approval, configuration or published binary.

## Private cash review · 29 December 2026

[Missing simulator receipt review](LOCAL-CASH.md#review-one-missing-simulator-acceptance) checks independently retained Journal evidence. Preserve the freeze even when the projection matches.

## Private contract history · 29 December 2026

[Original order summaries](docs/desktop-funding.md) now distinguish claim shares from perpetual realized P&L and margin flows.

## Private desk restoration · 29 December 2026

Restoration checks remaining quantity and basis for each holder and refuses inconsistent receipts. See [controlled offline reconciliation](docs/desktop-funding.md).

## Private offline diagnostics · 29 December 2026

[Export and recheck](docs/closed-copy.md) compare an installed diagnostic with two pinned observations. Larger controlled copies now use the bounded persisted reader.

## Local currency projections · 29 December 2026

[FX balance details](LOCAL-CASH.md) are available privately by strategy. The local backtest bridge checks reservation and settlement balances for securities and FX. Desktop results remain aggregate.

## Private PAPER change · 29 December 2026

An enabled economic publisher now detects a changed current pointer during replay and checks both writes. A detected substitution requires investigation and verified restart. See [operating limits](docs/runtime-options.md).

## Original historical inputs · 29 December 2026

Private development adds [historical archive verification](docs/closed-copy.md) to the control executable. It reads a pinned controlled copy and retained objects without executing archived binaries. No new operator approval or change to installed software.

## Competing claims before settlement · 29 December 2026

Private recovery blocks competing claims to an unposted execution or a matching provisional order or child identity. It preserves independent orders. Limitations.

## Pending decisions inside managed checkpoints · 29 December 2026

Managed checkpoints without a verifiable pending map, consistent accepted cursor and receipt identity cannot advance recovery. Preserve original files and history. Unmanaged reading and operator approvals are unchanged. Scope.

## Forward reconstruction on a private copy · 29 December 2026

Private `myrmeon-control` adds [offline reconstruction](docs/closed-copy.md) for a missing checkpoint on an originally pinned, controlled copy. The diagnostic comparison contains private state and cannot authorize resumption.

## Local security returns and replay identity · 29 December 2026

Private development only. The SDK checks that local results match the selected request. The [local study](LOCAL-CASH.md) now separates posted and pending sale P&L, open cost, unrealized P&L and posted fees for supported securities. No added operator approval. Desktop interaction is unverified.

## Post-RC01 implementation · 29 December 2026

- **Competing native child orders** — During Binance recovery, a conflicting Spot list leg or USD-M triggered order can keep the affected orders on hold even before the first trade appears. Unrelated symbols remain independent. No new approval step is required.
- **Worker input recovery** — Private development now refuses to resume a Worker from conflicting input records or incomplete cursor publication. Keep the original records for reconciliation. Only an unfinished line after a verified end can be repaired automatically. Existing version 1 writer output is unchanged.
- **Closed-copy verification** — A confirmed shutdown with a recorded Journal boundary now includes an optional `shutdown_boundary` in the final supervisor report. The [offline controlled-copy verifier](docs/closed-copy.md) checks the original capture. It grants no write permission and does not upgrade a lane.
- **Spot ownership and interrupted control** — In development, Spot contract details show where original purchases remain, cumulative transfers, costs, paid entry fees and recorded charges. Unsettled balances are labeled for the entire strategy book. Explicit periodic PAPER checkpoints require compatible Journal settings at lane preparation. Defaults and trading authorization are unchanged.
- **Consistent market availability** — Local market discovery now rejects inconsistent readiness and permission flags. A local cash result for a different mode cannot be displayed as the selected run.
- **Local backtest balances** — Local research separates queued orders from unsettled fills. Covered backtests show marked P&L when opening cash and final valuation support it. Missing valuations keep counts visible.

## Cancellation safety after a writer interruption in development

An interrupted strategy can leave a cancellation missing from local history. Affected resting, maker, conditional and list orders now retain the same restriction as plain Spot GTC orders. The original order remains visible. A fresh command alone cannot authorize another cancellation. A reservation with missing cancellation history cannot qualify for a [contract replacement or the sibling exception on a revoked desk return](docs/adr/0162-capital-cancel-history.md). This adds no confirmation to routine trading. Keep the original Journal for verified replay when an older snapshot lacks the required evidence. See [lane operations](docs/lane-operations.md) and [reader compatibility](docs/adr/0161-native-cancel-tails.md).

## Registered PAPER wallet fixtures in development

The controlled research Service can assign declared wallet aliases to one retained owner. A stale or missing lane can no longer reuse the original deployment when its separate wallet record survives. Interrupted settlement remains frozen during read-only inspection. This opt-in [fixture procedure](TESTING.md#registered-paper-wallets) changes no product license, live trading workflow or per-order confirmation. The frozen RC01 archives are unchanged.

## Queued strategy orders after account restrictions in development

A strategy order still waiting for its first write now expires from the queue if an account risk block comes and goes or a previously unobserved transport attempt is accounted for. A valid lease facing that restriction now reports RISK_RESTRICTED in gateway facts. Earlier versions could report STRATEGY_AUTHORIZATION_EXPIRED for the same account condition. Existing records retain their original reason. No new approval screen or automatic retry was added. See [the gateway decision](docs/adr/0159-queued-capital-risk.md).

## Completed orders after contract replacement in development

Opening a filled order from a previous managed subscription could return MANUAL_CONTRACT_SCOPE_MISMATCH after a successor took over the book. The [selected historical view](docs/adr/0158-terminal-contract-status.md) now verifies the retained admission independently of the open-order cancellation index. It remains read-only. Earlier frozen binaries do not include this fix.

## Prediction redemption recovery in development

A [retained receipt](docs/adr/0157-redemption-recovery.md) that disagrees with a recorded burn, credit or fee now blocks recovery. An inconsistent completion marker also blocks the affected plan. Preserve the original records and reconcile before considering another submission. This change adds no user confirmation.

## PAPER perpetual recovery in development

[Recovery](docs/adr/0156-paper-breach-recovery.md) now refuses contradictory maintenance records. Preserve the original Journal and snapshot for review if a restore fails. Late fills remain account facts. The first breach continues to stop sending. This change adds no order confirmation and is outside the frozen RC01 package.

## Private Spot history and desktop startup

The [original Spot contract](docs/desktop-funding.md#finding-the-owner-of-an-order-in-250-development) now reports settled movements, remaining original lots and reserved assets when the selected status agrees. The summary stays hidden if the Journal snapshot predates the selected Service status. Older history rows remain readable. The desktop requests that its MCP child leave Python bytecode out of the program directory. Both changes follow RC01 and have separate test evidence.

## Controlled Windows PAPER

Matching post-RC01 controlled Services exclude concurrent writers for the same venue and wallet across executable directories. [Limits and compatibility](docs/adr/0152-windows-paper-pool.md) apply to earlier builds and other hosts.

## Private portfolio simulation

The [operator SDK](LOCAL-CASH.md) can now run registered security and currency books against one balance. The controlled recovery check covered an equity sale and a blocked ETF purchase before settlement. Desktop, MCP and external routing are outside this change.

## Private settlement checks

The operator SDK and Replay can settle registered cash security and FX trades after the final observation. The [procedure](LOCAL-CASH.md#settle-pending-trades-after-a-replay) preserves the original cutoff and refuses outstanding order arrivals. Desktop controls, deployed services and live account behavior are unchanged.

## Private SDK for registered order books

Local operators can run a strategy on a registered snapshot history using the existing simulation profiles. The [SDK](LOCAL-CASH.md#run-a-strategy-on-a-registered-order-book) checks the original units, clock and visible sequence. The Agent can identify a candidate registration. Running it still requires local operator configuration. No new desktop control or live access was added.

## Private prediction history

The new controlled receipt comparison requires the matching test launcher. It can find a transaction omitted from both simulated discovery indexes. Default builds exclude this profile.

## Private USD-M history checks

After RC01, controlled history recovery requires the matching fixture launcher to supply its original execution commitment. Older launchers cannot qualify that scan. This applies only to the private feature.

A controlled recovery build now reports unowned historical perpetual trades and rejects inconsistent fees even when the account balance still matches. The feature uses a synthetic peer extension and is disabled by default. No product build or deployment is included.

## Controlled PAPER · Historical reconstruction

An isolated Service can reconstruct a verified historical account report without its original writer directory or Worker. A separate test command rebuilds the dated economic Journal on a blank private cluster. Both keep the account frozen. No production setting or installed product changed.

## Private validation · Paused PAPER recovery and prediction settlement

A controlled simulation can reconstruct its dated Journal on a new disposable database while it stays paused. Resuming requires new reviews. Backtest prediction claims now reject inconsistent resolution evidence, ownership or amounts when posting and replaying a settlement. Retained full facts receive additional checks on restore. These source changes have no installed or published build.

## Controlled prediction recovery · Missing trade rows

The local native adapter now compares the trade list with finalized wallet events. A missing row or conflicting read keeps recovery blocked, including when the order has closed and balances match. The comparison does not change production RPC access or trading permissions.

## Historical prediction fills · Private development

The controlled Service can find a completed fill when its order is missing from the local record and the wallet has no open orders. It reports the unmatched execution and keeps recovery blocked. The check also runs during delayed personal recovery. Production behavior and default permissions are unchanged.

## Controlled prediction recovery · Private development

A restarted Service now checks native wallet orders even when the recovered Journal contains no local order and the account balance is unchanged. An unmatched order or an incomplete comparison keeps recovery blocked. The personal GTC recheck also requires a fresh wallet comparison. This change is limited to the controlled native adapter.

## Stopped strategy diagnostics and recorded charges · Private development

- Stopped PAPER strategies can report a pending refusal separately from an incomplete input log. Delivery remains unconfirmed after loss of the original proof.
- Original contract details now count orders with unresolved obligations and total recorded fill fees by currency. Multi-page totals require a complete read of the same Journal revision.
- Controlled prediction-market recovery tests now cover partial orders and an unresolved fee. No change to live trading authority or fee allocation.

## Contract history and recovery checks · Private development

- Open a strategy in **My orders** to see the original contract's orders, fills, trade fees and accepted or rejected decisions. A change of Journal revision requires a fresh read. Personal orders retain the `manual` label.
- The PAPER Worker rejects duplicate or unmatched pending release refusals. Interrupted checkpoint persistence was exercised on a separate test copy.
- Local USD-M checks now cover lost orders with open positions. Automatic recovery of an unknown order's owner remains unverified. No installation or release was made.

## Orders and funding · Private development

**My orders** now distinguishes personal tickets marked `manual` from strategy orders. Select a linked strategy to view its original contract version in **My contracts**. External and unassigned rows remain separate. The [order guide](docs/manual-live.md#finding-the-original-strategy-in-250-development) covers incomplete lists and read-only inspection.

USD-M reconciliation now blocks a complete wallet statement that loses earlier funding payments. The engine checks all new funding owners and the resulting wallet balance before posting the batch. Unresolved settlement evidence keeps net performance incomplete.

## Shared PAPER · Private development

The writer now saves a competing placement refusal before delivery when the original unsent release awaits the Journal. Failed input storage blocks checkpoint advancement. Pending refusals includes interrupted and ordinary approved cases. Older incomplete evidence still blocks recovery.

## Perpetual backtests · Private development

Replay now honors `domain.perp` and rejects conflicting margin policies or unsupported sizing instructions. Check prior research that relied on nested configuration. Private comparison covers independent simulation and stopped recovery. No installed build changed.

## Private development · 28 December 2026

Reverted redemptions with gas paid by the selected wallet now retain an [unattributed fee](TROUBLESHOOTING.md#redemption-reverted-after-paying-gas). The fee stays in account reconciliation. Affected accounts require a matching Journal and checkpoint reader. This change has only been exercised with synthetic evidence.

USD-M funding queries now check overlapping history for missing payments. While a perpetual account has unresolved observations, net realized profit is unavailable. Previously booked cash remains visible. See [reconciliation guidance](TROUBLESHOOTING.md#perpetual-net-profit-is-unavailable).

**Market data → Imports** now lists registered sources, field mappings and missing values. Move a registration to Trash or restore it without deleting original bytes. **Strategies → Backtests → New backtest → Local data** searches by symbol, provider and venue. Temporary observations and strategy runs stay out of backtest history. **Settings → General → Local instruments** offers optional diagnostics.

[Local research](LOCAL-CASH.md#retain-and-find-source-fields) supports separate source mappings, eight typed projections and native quality checks. The [large Bar workflow](LOCAL-CASH.md#large-bar-files) now supports library registration and time-limited research reads. MCP returns nanosecond timestamps and sequence counters as decimal strings in `read_dataset_rows`. Existing version 1 catalogs remain readable. The shared PAPER interruption change is restricted to a controlled test owner. No release, installation, connection or new trading permission is included.

## Shared PAPER recovery

An [opening placement that sends zero bytes](TROUBLESHOOTING.md#shared-paper-placement-still-waiting) now keeps the first-write checks active. A later order requires a fresh strategy decision after confirmed release of the prior reservation. No automatic retry or new trading authority is provided.

## Private Replay signal input

A [local stream](LOCAL-CASH.md#drive-a-spot-strategy-from-a-separate-reference) can drive one funded spot strategy with repeated reference observations. A stale target bid suspends valuation of open inventory. Existing finite runs retain their format. No new live operation or installed release.

## Shared PAPER after a hold

A resumed strategy's first placement now checks its checkpoint and receipt history after a hold. Missing or replaced original STOP evidence can block the first write even after queueing. See [the review boundary](docs/adr/0126-shared-write-review.md). Tested locally with synthetic data. No installed build or real venue access.

## Local strategy fees

[Private version 3 programs](LOCAL-CASH.md#track-fees-after-a-strategy-trades) can account for a delayed quote fee, confirmed zero or correction on a strategy fill. An outstanding debt can freeze a sibling proposal. Version 1 and 2 requests keep their original model choices. No desktop feature, external data connection or installed build is included.

## Controlled publication inspection

A [private diagnostic](TESTING.md#interrupted-publication) can now distinguish an observed fill or settlement from an absent Journal row after a process loss. Both outcomes keep the experiment frozen. This adds no live venue access, manual order feature or product migration.

## Private PAPER recovery experiment

A controlled trading Service can record a local strategy session in a disposable Journal, pause the Worker and post a due delivery while paused. The [new comparison](TESTING.md#dated-service-with-a-private-journal) requires test binaries. It adds no order-entry screen, live data connection, database migration or installed option.

## Controlled PAPER pause experiments

A [private test profile](LOCAL-CASH.md#pause-a-local-paper-experiment) lets an isolated Service pause and resume a local program across scheduled delivery. Existing installations and ordinary Spot resume requirements are unchanged.

## Separate strategy process for local simulation

[Private Windows Replay](LOCAL-CASH.md#use-the-independent-strategy-process) can run dated programs in a pinned sibling Worker. The new command preserves existing stream inputs and cursors. A failed exchange stops publication. It does not enable managed trading or external market access.

## Private local strategy experiments

[Incremental programs](LOCAL-CASH.md#follow-a-strategy-one-book-at-a-time) can now observe a warmup period, buy and sell according to separate conditions and follow different listing calendars in a shared account. Local books and clocks are the only event inputs. The old account format and single-rule experiments retain their original interpretation. No installed product, external source or live route changed.

## Private development · Native cash strategies

[Local Replay](LOCAL-CASH.md#run-one-program-on-several-markets) can generate simulated equity, ETF and FX orders from a native program using only book and clock input. The first implementation's duplicate buy before delivery was corrected. The controlled Spot observer also checks a historical revocation after four receipts. No external market access or installed build changed.

## Private 2.5.0 development · Incremental local simulation

The [local Replay command](LOCAL-CASH.md#stream-a-private-ordinary-cash-run) accepts an ordinary cash book at a time and supports verified continuation after a settled row. Existing batch commands retain their original input contract. The [offline audit](LOCAL-CASH.md#audit-a-retained-cash-cut) distinguishes a partial receipt history from a settled prefix without contacting a database. The controlled Spot recovery check now distinguishes a second independently acknowledged desk order from an unconfirmed order and a copied client tag. No trading permission is restored. These are local development checks. No installed or published version changed.

## Private development · Managed fee verification

The [PAPER test owner](docs/adr/0114-managed-paper-first-fee.md) can now verify a delayed first charge after gross delivery, including a separately interrupted wallet update. Ordinary zero-fee reports and existing confirmations keep their meanings. A standard account reader refuses the new private fee field. No new operator setting, installed application or published binary is available from this experiment.

## Private fee verification · 28 December 2026

A [Core-only fixture](TESTING.md#first-quote-fee-on-a-paper-buy) can retain an unreported quote fee after a simulated buy. The default build excludes these writers and rejects their new hold. Ordinary zero fees, existing saved strategies and the managed PAPER confirmation test retain their earlier behavior. No operator configuration or installation is required.

## Private PAPER verification · 28 December 2026

Added a controlled [built-in EMA recovery comparison](TESTING.md#compare-the-three-managed-workers) and a separate first no-order scenario for three Workers. These are developer fixtures. There is no change to installed strategies, account access, production defaults or available markets.

## Private managed Rust recovery checks

The interleaved test includes one reviewed Windows Rust callback. Its first post-recovery sale agrees with a continuous control. The experiment has no effect on installed permissions or support for other programs.

## Shared PAPER recovery in private tests

A managed Python test now compares the first sale after a pause and two replacements with an uninterrupted run. The stopped sibling's purchase settles in the shared account without a callback to the target. The test requires a dedicated fixture. No installed feature, new authority or default change follows.

## Private 2.5.0 development · Repeated fee evidence

A local shared PAPER experiment checks that confirming a previously charged execution fee across restarts preserves cash and realized performance. The new proof is confined to the controlled test owner. Product settings, trading permissions, installed software and published artifacts are unchanged.

## Private 2.5.0 development · Shared PAPER partial fills

A controlled process check now exercises two same-price trades under one order, their interim reservations and an independently authorized sale after restart. This fixture does not enable user callbacks, new order shapes or automated resumption in the ordinary Service. No installation or publication occurred.

## Private 2.5.0 development · Delayed quote fees

The [reported IOC simulation](LOCAL-CASH.md#confirm-or-correct-a-fee-after-execution) accepts delayed charges, explicit zero fees and signed replacements in BACKTEST and PAPER. It tracks cash shortfalls and attributes corrections after a partial or full sale. The existing two covered models retain their prior fee timing. No new exchange access, product Worker permission, installation or distribution is included.

## Private 2.5.0 development · Multi-level covered simulations

The private Replay command can now match a single funded IOC across up to eight prices under the explicit `levels-ioc/1` model. Fixed and minimum charges respect the order or fill scope. Existing `top-ioc/1` requests retain their original format. See [usage and compatibility](LOCAL-CASH.md#match-several-prices-on-one-order). Neither the installed application nor published releases were changed.

## Private 2.5.0 development · Paused Python event delivery

An isolated PAPER test now uses an event-dependent Python strategy across two restarts. Its close decision depends on both fills observed during a genuine pause. The [test procedure](TESTING.md#paused-python-fill-policy) requires a controlled build and a disposable database. Product eligibility and defaults are unchanged. No installer or published release includes this result.

## Private 2.5.0 development · Paused market history

A managed PAPER resume now checks the original input history before recording approval use. A clean account refresh must preserve the saved market data and quality history. The Worker restores previously recorded duplicate and stale-generation counts. [Recovery guidance](TROUBLESHOOTING.md#a-paused-paper-strategy-has-an-unverifiable-input-history) covers incompatible historical files. The controlled observation experiment adds no user-facing callback permission. No release or installation.

## Private development · callback order after restart

The external strategy receiver now rejects an economic position reused or moved backwards across Service epochs. An identical last event remains safe to repeat. [Private tests](docs/adr/0103-paused-step-commitment.md) retain an independent receipt commitment for interrupted callback checkpoints. Existing checkpoint formats and ordinary PAPER activation restrictions are unchanged. No installation or public release.

## Private development · paused Worker acknowledgement

Paused PAPER now rejects early checkpoint submissions and withholds the success message until the account boundary is saved and the candidate image is checked again. An interrupted launch may remain stopped with both approvals already used. See [the recovery guidance](TROUBLESHOOTING.md#paused-paper-stayed-stopped-after-a-launch-reply). No new public option, stored format or installed update.

## Private development · shared PAPER recovery

A conflicting receipt during replay leaves the pending decision and original outcome available for inspection. A [controlled test receiver](docs/adr/0101-witnessed-paper-refusal.md) can record one witnessed refusal without resubmission. Ordinary stopped PAPER still requires a genuine pause. No new operator command, product checkpoint format, desktop release or installation.

## Private development · dated assets

Local covered delivery exercises whole shares, cash FX and partial valuation. [Historical bindings](docs/adr/0094-historical-product-selection.md) preserve existing routes. The new profiles have no installed configuration, external transport or desktop controls. Nothing was deployed or published.

The private inspection command also accepts a [session-aware reference request](LOCAL-CASH.md#observe-a-dated-market-without-an-account). Only a fresh, eligible book yields a current EMA comparison.

The private [funded session example](LOCAL-CASH.md#match-a-funded-session) exercises competing orders, delays, reservations and paired delivery on a synthetic tape in PAPER and BACKTEST.

Private Replay now supports [one reference comparison and a separate simulated cash target](LOCAL-CASH.md#use-an-independent-target). New cash runs can select version 3 to avoid a spurious refusal after a rejected and an accepted empty decision. Existing reports require their original version.

Private development now includes a [guarded comparison of interrupted local cash experiments](LOCAL-CASH.md#check-recovery-of-an-interrupted-simulation). The test-only owner verifies outstanding receipt effects without resubmitting orders. No installed application or trading permissions changed.

The private [covered delivery check](LOCAL-CASH.md#check-pending-shares-and-currency-delivery) now compares pending shares and currency legs through two local database losses in each mode. The default reader rejects this experimental format. There is no new product import option.

Private testing now includes [unconfirmed deliveries](LOCAL-CASH.md#diagnose-an-unconfirmed-delivery) across successive simulated writers. AAPL and SPY can both be partially filled in the test. No user-facing writer or authorization change ships here.

The private [archive import exercise](LOCAL-CASH.md#check-an-interrupted-archive-import) also covers a second complete database loss with obligations still outstanding. There is no customer database import or migration command.

## Private work in progress · local cash

The [local example](LOCAL-CASH.md) adds v2 decision schedules and retains exact v1 replay. Controlled Spot recovery checks a narrow later allocation. Neither change enables a live route. [Validation](VALIDATION-2.5.0.md) covers private checks only. No release or installation.

The private build now reports an unresolved shared PAPER rejection on the matching stopped strategy when the old session can be verified. Delivery remains unknown. [Troubleshooting](TROUBLESHOOTING.md#a-stopped-paper-strategy-shows-a-pending-receipt) explains both blocked states. A restored lane rejects conflicting routing fields and a decision identity that contradicts its proposal. Both controlled Spot import fixtures now require [pre-loss evidence from the trusted test parent](docs/adr/0085-controlled-spot-custody.md). Existing Journal and economic checkpoint encodings are unchanged. The local listing reader and copy tests enable no new external venue or installed capability.

A resumed shared PAPER Worker now [rechecks its first placement](docs/adr/0088-shared-paper-first-placement.md) after a no-order result. A changed or missing original approval sampled by the writer before the first byte closes that scope. No external mode is enabled by this change.

The private Replay command can [inspect a local cash book](TROUBLESHOOTING.md#inspect-a-local-cash-book) without opening an account. It lists the observed revision and historical spreads. It can also [simulate and continue](TROUBLESHOOTING.md#continue-a-synthetic-cash-run) a fixed local cash tape using isolated strategy allocations. Only fully settled row boundaries are supported. The lost-reply and empty-database checks remain separate test procedures.

Private controlled Spot recovery can account for actual fills on a partially canceled or expired order after confirmation, including a finalized zero quote commission. Older checkpoints cannot reconstruct observations they overwrote. Trading remains blocked on this recovery path. The [controlled archive reader](docs/adr/0081-quarantined-spot-archive-replay.md) requires both fixture features, a synthetic account and a stopped replacement. Ordinary builds reject its configuration. No automatic account reopening or production import is included. [Original receipt capture](docs/adr/0082-controlled-spot-placement-receipts.md) is opt-in on a fresh synthetic private desk. A missing placement reply leaves the order unassigned even after its open status is known. [Controlled capital history](docs/adr/0083-controlled-spot-capital-history.md) also supports confirmed settlement of two strategy buys after the original cash snapshot. It requires separately retained acknowledgements and decisions. No grant is recovered.

With execution preconnect explicitly enabled, the client can schedule a single standby ahead of the estimated next request. Placement reuse and cancellation now use separate sockets. Cached connections face a second check at first write. See [operating limits](docs/lane-operations.md#execution-connection-settings). Default write reuse remains off.

The controlled [unfilled cancellation check](docs/adr/0076-controlled-spot-unfilled-cancellation.md) can remove a confirmed hold without a new account credit. A separate [controlled settlement procedure](docs/adr/0079-controlled-spot-settlement-batches.md) requires preserved cash allocations and a complete statement. No live importer or new permissions are enabled. A shared PAPER first decision now also requires an unchanged original checkpoint and checks any newly published candidate against the first proposal.

Private [Spot history tests](docs/adr/0075-controlled-spot-history-continuity.md) now retain a selected archive requirement across restart and show terminal history after loss of local orders. The tests keep unsettled holds. No desktop action or connection default changed.

In private shared PAPER, [version 4](docs/adr/0074-shared-paper-pair.md) accepts a pause request for a deterministic strategy with exactly two acknowledged BUY IOCs from one decision. Both must settle before a separately approved resume. Earlier protocol versions retain their original limits.

Private fixtures can [identify historical Spot responsibility](docs/adr/0073-controlled-spot-origins.md) after losing the local order index. Ordinary startup, desktop controls and trading authority are unchanged.

Private development builds reject simulated trade records after a known terminal and recheck historical balances before shared PAPER resume. Controlled Spot checks now compare early pages with a second traversal and can [correct overlapping holds](docs/adr/0072-controlled-spot-attribution.md) in a ranged fixture. No new operator command, automatic order reassignment or trading permission is available.

The private [PAPER version 3 protocol](docs/adr/0071-shared-paper-pending-ioc.md) can seal one acknowledged local BUY IOC while its fill is still in delivery. It requires verified settlement and renewed approval for both the target Worker and Gateway. Older pause protocols retain their eligibility rules. The first market account and proposal revision must match the verified checkpoint. Controlled Spot scans reject a future-dated opening wallet and conflicting cumulative quantities. No installed client, external account access or new LIVE authorization is included.

The private [controlled Spot continuity record](docs/adr/0069-controlled-spot-terminal-facts.md) now binds terminal orders to their trades. Prior records with terminal IDs alone block replacement. Preserve both files. This change affects only the controlled fixture reader. Both controlled readers now check the open list again before the final wallet. A changed order blocks the acquisition even if wallet totals match.

The private [shared PAPER restart prototype](docs/adr/0068-shared-paper-restart.md) can resume one explicitly paused installation after the other installations stop. Both the Worker and Gateway require fresh approval. Approval records with malformed use flags or blank approvers are rejected. The earlier exclusive procedure remains available. [Lane operation notes](docs/lane-operations.md#scoped-stop-and-order-recovery-in-25-development) describe the restrictions. The controlled Spot history reader now compares recent and paged orders and trades. A matching scan alone cannot authorize a send. No installed release is implied.

My contracts can display the original Binance trade ID beside a recorded fill. Old history pages without that field remain readable. [Order verification](docs/desktop-funding.md#checking-a-fill-after-contract-replacement) explains which receipt to select.

The private controlled Spot desk supports independent grant total and time limits. Both start enabled. Task and account limits still apply. Manual extensions can add 24 or 48 hours from the confirmed deadline. The [renewal experiment](docs/adr/0067-controlled-grant-renewal.md) requires explicit opt-in and a separate operator process. Ordinary LIVE and PAPER accounts do not accept these experimental switches.

Windows shutdown diagnostics now report unconfirmed termination when a component tree cannot be verified after Service reconciliation. [Operator guidance](docs/lane-operations.md#confirming-a-windows-shutdown-in-25-development) explains the distinction. Development checks used private staged files, synthetic accounts and an unsigned debug window. No release was installed or published.

**Windows desktop** · The development tree retires web launchers and Linux product installers. External PostgreSQL hosts and portable platform code remain supported by their own paths. Update the separate Python 3.12 environment from `mcp/requirements.lock.txt`. Diagnostics check the desktop executable and private bridge without opening a browser. The current lane's fault panel separates run-specific and shared records. The optional affinity check now uses `--cpu-bridge`. No release ZIP has been published.

**Windows development changes** · The [versioned installer](docs/MIGRATION.md) keeps separate physical copies even for forced replacement. The old updater accepts comparison only. Default uninstall requires one literal match. Installed callers reject stale ordinary requests and direct the operator to reconnect. An unconfirmed Windows process-tree shutdown prevents Supervisor replacement. These controls still need installed validation.

**Funding and recovery** · The desktop funding view can show total finite allocation capacity and a separate amount for the selected Task. A lost controlled cash-return response can be recovered by command identity. Three Worker bindings reproduced the first proposal after stopped fills, delayed fee confirmation and an owner change. No cross-mode execution grant or live deployment was tested.

**Execution and reserves** · Binance book gaps now clear price and book evidence for direct execution feeds as well as mapped public feeds. The [recovered sale](docs/adr/0063-recovered-independent-spot.md) is a test-only experiment. A [revoked controlled Spot desk](docs/adr/0064-revoked-desk-cash-exit.md) can return a separately approved flat cash balance while another strategy retains a confirmed reservation. This does not support returning unsettled inventory.

**Continuous PAPER recovery** · A controlled [explicit pause](docs/adr/0061-paused-paper-authorization.md) preserves the original installation over two Service restarts. It requires a new approval and verified account before accepting a fresh decision. An emergency STOP remains ineligible. This excludes shared accounts, callback strategies, capital-managed Workers and LIVE.

**Expired desk review** · [One additional Task](docs/adr/0062-expired-task-addition.md) can be reviewed against unchanged prior limits in the development Core. Its approval grants no cash or trading right. The connected controlled bridge resolved a lost allocation reply after restart. LIVE is unchanged.

**Replay quality** · B13 depth and visibility tests now distinguish a reconstructed book after a gap from valid coverage. Eligible modeled inputs apply delivery delay once. Recorded inputs reject an extra delay where the original arrival is already known.

**PAPER inspection after restart** · An approved read-only Worker can [reopen the original sealed checkpoint](docs/adr/0060-repeatable-clean-paper-restore.md) after the inspecting Service exits. Each new Service needs its own approval. The stopped Worker receives no market cuts, trade callbacks or interval settlement notifications. The Service continues accounting for fills. Generic Worker readiness cannot promote an inspection to execution readiness.

**Controlled Spot restart** · [Native recovery checks](docs/adr/0059-controlled-spot-history-at-restart.md) now compare signed order and execution history against saved identities after replay. The synthetic peer with anonymous orders cannot establish complete history from wallet balances. This change is limited to the development fixture build.

**Controlled Spot history** · [Development fixtures](docs/adr/0058-controlled-spot-order-continuity.md) now retain known exchange order IDs across capital owner replacement. An incomplete or conflicting saved record blocks independent admission. Ordinary scans remain diagnostic. Live trading permissions are unchanged.

**Managed PAPER recovery** · A replacement deterministic Worker now waits for [file verification](docs/adr/0057-managed-paper-catch-up.md) before processing new inputs. Use matching development binaries. If verification fails, the strategy remains unavailable for automatic decisions. The change grants no new live authority.

**Controlled recovery checks** · [Known exchange orders and managed PAPER checkpoints](docs/adr/0056-observed-orders-and-managed-capture.md) extend the development fixtures. Conflicting anonymous orders invalidate the controlled sale proof. The Worker test uses the normal process entry point and rejects all fresh proposals at a local peer. No automatic resumption or live permission has been added.

**Delayed trade fees** · [Reconciliation](docs/adr/0055-late-fee-evidence.md) now protects pending Spot fills against conflicting fee currency, reuse of a settlement ID for another trade, malformed owner fields and statements that predate execution. Redelivering the same incomplete trade after its fee has been established can leave the order settled. Existing disputed records still require reconciliation. No stored format or trading authority changed.

**Controlled history and checkpoint checks** · [Ordinary arrays and a prior Worker image](VALIDATION-2.5.0.md#ordinary-arrays-and-nonempty-worker-state) extend local test coverage. A consistent scan cannot authorize a sale. The external Worker comparison preserves earlier activity without enabling live resumption.

**Development verification** · [Signed fixture reads and Service restarts](VALIDATION-2.5.0.md#signed-history-and-service-restarts) exercise a synthetic Spot account and two external strategy SDKs. The new counted history format requires metadata supplied by the local peer. The first decision is compared offline. Normal account restrictions and live resume behavior are unchanged.

**Controlled recovery checks** · The [independent sale](docs/adr/0051-independent-spot-sale.md) and [paused Worker](docs/adr/0052-paused-worker-commit.md) are development fixtures. They add no supported live permission or public resume command. Keep the new synthetic admission records and offline checkpoint files in disposable test data. No installation or publication is included.

**Replay and settlement** · In development, [ordinary simulated Spot orders](docs/adr/0050-simulated-spot-rounding.md) allocate rounding across fills. Historical tests with split fills can produce different fees or avoid earlier rounding debt. Synthetic comments and blank lines preserve consumed depth. Scheduled replay drops stale producer generations before execution and includes their counts in data quality. Controlled Spot recovery [retains the fee increase](docs/adr/0049-missing-spot-fees.md) while an outside order is missing. Keep older clients away from new records.

**Experimental online learning** is opt-in per calculation plan. [Model adoption](docs/adr/0044-experimental-learning.md) is separate from background saving. Native Rust component implementations overriding the former adoption hooks must move them to `ManagedLearning`. Worker and backtest reports omit empty learner diagnostics for ordinary rolling statistics. The [MCP component list](mcp/README.md) identifies available learners separately from pinned descriptors.

[Window training](docs/adr/0043-window-fit-and-recovery.md) on Candle v2 starts fresh each time. Predictions can differ from earlier builds. A gap revokes pending training work immediately. [Economic callbacks](docs/adr/0042-callback-baselines.md) preserve changes across skipped inputs. Incomplete helper checkpoints require replay. These are private source changes. No installation, artifact migration or release is implied.

[Order history](docs/desktop-funding.md#reading-orders-in-250-development) now separates the page from all orders in the verified scope. Missing status stays unknown. Changed Journal evidence requires refreshing history. Terminal orders with residual holds show pending settlement. The controlled Spot inventory calculation now preserves each order's fee shortfall. Contract history checks the original funding identity and follows late fills across replacement. After a ledger change, older Spot estimates are historical only. [Controlled Service recovery](docs/adr/0046-spot-recovery-quarantine.md) can keep an unassigned resting order across restarts without booking a strategy trade. New controlled [mixed](docs/adr/0047-mixed-spot-quarantine.md) and [first-event](docs/adr/0048-empty-spot-writer.md) records preserve these obligations. The static Spot test lane also pins the exact lease in its epoch record. Earlier unpinned empty streams remain blocked. Keep the test readers and writers together. Independent trading with ambiguous external obligations remains blocked.

My Contracts now searches by account alias and displays the available contract reference. Receipts without a matching contract are available separately for inspection. A shared strategy or allocation no longer links them to the replacement book. Trading Records identifies duplicate names with list-local instance numbers. Technical identifiers remain available in details.

The development contract inspector keeps a [strategy STOP receipt](docs/desktop-funding.md) visible across failed status reads. The bridge returns a scoped receipt first. Older clients expecting STATUS require an update. New [PAPER traces](docs/adr/0041-paper-trace-installation.md) are installation-specific. Ambiguous old traces cannot supply a verified decision page. Upgrade the Service and readers together.

A missed adaptive trigger now invalidates the prior target even if the event and strategy use different freshness or depth settings. [Mixed spreads](docs/adr/0040-mixed-spread-triggers.md) wait for a direct quote. Research method candidate staging can resume with exact prior copies. Modified drafts remain protected.

Managed Worker checkpoints now require consistent decoded state and readable restore metadata in both existing formats. Negative warmup or accepted-decision counts are rejected. The checkpoint evidence does not establish pause and resume support.

The private source now retains [possible lost cancellations](docs/adr/0034-spot-cancel-tail.md) across Spot recovery. Managed contract STOP checks [the intended target](docs/adr/0036-scoped-stop-identity.md) and retains durable command identity. New desktop position takeovers [check the retirement list at commit](docs/adr/0037-position-takeover-review.md). Rust callers using `CapitalCommand` literals must specify the optional review field. Position transfers after authorization require [verified financial revisions](docs/adr/0035-grant-deadline-and-revision.md). The [private renewal review](docs/adr/0038-private-grant-extension.md) sends no command for identical active terms. A later deadline alone preserves the generation and individual contract deadlines. [Version 3](docs/adr/0039-grant-confirmation-replay.md) preserves the revision pair introduced in version 2. A restart with only the new intent keeps the old deadline. A position transfer requires the confirmed grant and the original revision evidence. A lost renewal reply remains available for original-ID lookup. Keep older readers fenced after new records. Installation, migration and publication are outstanding.

Private source now retains [claim execution positions](docs/adr/0032-claim-execution-order.md) across receipt batches. An earlier proved purchase may be inserted before intact inventory. A disputed settlement or an unscoped historical redemption can require reconciliation. Older-reader compatibility with new positions and insertion records has not been established.

Strategy Center uses [recorded registrations and report revisions](docs/adr/0033-research-revisions.md). Incomparable versions have no latest label. The workspace can show a successful run with incomplete or unknown coverage. Generated native backtest summaries include the verdict. External Markdown copy uses the displayed body and Save preserves the full source. Reopen a changed file before acting. These features require matching development components. Native desktop and installer verification remain pending.

In private development, [position transfers](docs/adr/0029-transfer-accounting.md) move open basis with inventory and preserve prior loss history. When reviewing a claim, check its registered fee against your ceiling. A lower ceiling can prevent the order. Task turnover is separate from principal. Perpetual strategy rules now see gross realized closes across their own symbols, including flat positions. Check rules that read `REALIZED_PNL` before upgrading. The [operating guide](docs/lane-operations.md#reviewing-limits-and-transferred-positions-in-development) explains scope and valuation. Waiting request recovery now starts before the first status or preview query.

The development client checks the full report against its original task record. An older task without a verified identity stays unverified. Pair the new client and host when reading these reports. Study comparisons exclude expired observations and flag distinct simultaneous trades without a trusted sequence. Capture history preserves elapsed gaps and supports explicit trade channels. Separate cancellation and transfer work remains in isolated staging. These changes have no installed desktop or release qualification.

Private development now retains disputed terminal outcomes through restart. A late verified fill can settle while the remaining reserve stays restricted. An affected image needs a reader that understands [the new Core state](docs/adr/0027-terminal-evidence.md). The Polymarket adapter retains a refused initial report delivery for another attempt in the same monitor. The order is never placed again by that retry. Unverified response fields cannot authorize a release. A failed startup query now passes its observed order constraints to the matching monitor. The handoff is local to that startup. A later process still needs fresh venue evidence.

Recovery diagnostics now distinguish the static-only observer limit of 32 claims, the combined limit of 576 and the independent event budget. Expiry alone cannot remove a claim with an outstanding local obligation. The [capacity trial](docs/adr/0026-recovery-capacity.md) does not change the default Journal reader or its two-million-event ceiling.

In development, Polymarket restores verified ticket markets before querying original orders. Binance can retain independent Spot results when one order is unresolved. A signed standalone OPEN requires explicit list membership of `-1`. Conflicting orders remain isolated until fresh recovery. A verified late OPEN preserves booked partial fills. [Compatibility notes](docs/adr/0025-order-identity.md) cover the new correction and the experimental Spot inventory record. In-process personal rechecks and multi-order inventory writes are limited to controlled tests.

The private 2.5 launcher records an explicit raw-byte SHA-256 format for account witness files. Existing runtime pins keep canonical JSON validation. A personal liability-only restart retains its current-resource requirement in status, financial recovery faults and the Agent summary. [Operating guidance](docs/lane-operations.md#stop-drain-and-retain-evidence) covers the file and status fields.

Unreleased. The Windows recovery suite now includes a controlled zero-fill order missing from the local Journal. The [observed recovery gap](VALIDATION-2.5.0.md) blocks release. No production session reservation, wallet change, trading default change or upgrade is authorized by this test.

- The controlled allocator reserves disjoint identifiers ahead of use. Range-bearing state requires a compatible reader and independent venue coverage. Production activation stays disabled.
- A read-only loopback experiment records one unassigned Spot order and its outstanding hold without a new placement or invented owner. The fixture supplies complete-page evidence. LIVE recovery remains gated.
- Account STOP is available to a registered desktop owner without a strategy Grant. It separates closure, local revocation and Journal persistence. A working order may still fill. A Worker reports unexpected input loss as a failure.
- Reader retry count zero now means one initial attempt. Capture results distinguish execution, data availability, Raw integrity and coverage. Shared archive readers check frame completion and outcome bindings. Rolling projection runs separately from recording.
- Backtest submission reserves a command ID before dispatch. Changed inputs require fresh validation. Unresolved receipts are paged independently of completed tasks. One pinned observation can be replayed at its exact visible time.

Use matching renderer, Tauri host and bridge builds. See [desktop operation](desktop/README.md#25-development-behavior) and [capture guidance](docs/capabilities/Market-data.md). Packaged desktop, upgrade and rollback acceptance remain open.

# Myrmeon 2.4.0

**English** · [简体中文](RELEASE-NOTES_CN.md)

Position transfers preserve lot costs and fees. The desktop distinguishes contract activity from unconfirmed orders and suppresses console windows for native status queries. Polymarket diagnostics now classify ambiguous replies without retrying the order. [Validation and limits](VALIDATION-2.4.0.md)

Personal accounts support a reviewed P1 handoff. Keep a compatible reader for Journals containing this recovery event. Fixed Python probe quoting in Windows PowerShell. See [ADR 0021 · Recovering a candidate switch](docs/adr/0021-candidate-maintenance.md)

**Cash strategies** · The desktop can activate a reviewed Python or Rust process on the native Worker. A registered Polymarket outcome can be used for the first grant. Transaction records use the selected account. Event review now shows one order at a time.

**Transaction records** · Account orders combine one-time and strategy orders for the current service, newest first, 25 per page. Expand a row to inspect fills. Binance and Polymarket check instrument precision on new orders. MCP can [draft a contract](docs/contract-generator.md) for review.

**Fee handling** · Omit `fee_upper_bps` on a manual ticket or continuous contract to use the registered reserve basis. On first setup Binance reads signed symbol commissions for the selected account and rounds the highest supported rate up to whole basis points. Polymarket uses the market schedule. A supplied contract ceiling is checked during review. Paper and Replay share simulation fee calculations. No fee query runs in the order dispatch path. Refreshing a Polymarket quote updates the draft, not an existing registration. Running accounts do not automatically replace registered reserves.

**Windows** · Order receipts now show delivery status separately from account connectivity. Eligible fixed GTC limits can proceed without a local book. The primary desktop Reader can reconnect and rebuild its book. See [order handling](docs/manual-live.md).

**Recovery** · Deploy Service and Journal together for [emergency recovery](docs/adr/0015-risk-journal.md). Preserve pending risk journal files. See [PostgreSQL setup](docs/postgres-service.md). Funding now distinguishes an exited service from an unconfirmed status.

**Database** · Journal and service use a paired idle probe. Test both binaries together. Automatic local database startup is pending.

**Account status** · Separate database and legacy-service notices, account strategy totals and on-demand historical P&L. Consumers of `strategy_performance` should request `--action status --performance historical`. [ADR-0014](docs/adr/0014-status-history.md)

For verified Binance Spot and Polymarket cash accounts, the owner may set, raise, lower or disable daily loss and drawdown limits individually on the account, Manual or a strategy book. Existing triggers survive edits. Resume requires separate confirmation. [ADR-0011](docs/adr/0011-owner-loss-controls.md)

[ADR-0012](docs/adr/0012-desk-cancellation.md) The owner can cancel an identified cash strategy order under its current contract, including after expiry, revocation or renewal of the same Grant. Cancellation reuses the service deadline, contract, allocation, grant generation, order revision and journal receipt. Automatic wind-down still requires a lease and approved exit terms. Group exit readiness checks the lease too.

Revolving books defer the buy fee for open units. When POL costs lack a conversion, settlement is pending or attribution is uncertain, net profit and return are unavailable and alerts pause. Reporting leaves principal, fee liabilities, settlement and transfer eligibility unchanged.


## Breaking change requiring account reinitialization

**Reconcile actual exchange state before resetting.** Stop previous writers and check balances, holds, outstanding orders, partial fills, positions, fees, unsettled claims and margin obligations. Do not cut over with unresolved exposure. Use an empty, isolated database and fresh approvals. Prior profiles, contracts, events and checkpoints are not imported. No existing data is deleted automatically. Follow the [reset procedure](docs/live-account-upgrades.md).

- One request ID binds to one set of terms. Conflicting previews and receipts cannot take over the original order. Manual principal approvals and contract activation share a rollback-resistant clock. Replay checks the same principal constraints as submission.
- A non-quote redemption without a conversion marks the affected book’s result as partially valued. Old redemption checkpoints require reinitialization. Gains do not block transfers of verified free cash.
- [Cash books](docs/cash-books.md) retain the current grant and task limits. The owner can change the budget and expiry in a single review. Separate profit settlement, reinvestment policies and duplicate continuous cash contract principal are removed. Renewal preserves charged losses and cannot move funds or restart trading.
- Binance Spot and Polymarket share a desktop account opening. Manual retains funds and positions. Each manual request requires confirmation. Continuous strategies require a separate principal grant and contract confirmation. Funding alone cannot launch a strategy.
- After a cold start, recover economic state and orders. The writer treats previous time-limited static Live leases as closed, even if their deadlines appear to be in the future. New trading requires a fresh review. Receipts and restart commands cannot renew them.
- Expiry closes a specific generation across clock rollback and restart. USD-M retains its separate margin liability rules.
- Binance Spot, Polymarket and Binance USD-M use native manual requests for Live `SINGLE_EXECUTION`. Preview, confirm and reconcile by request ID. This removes the static single-order Worker path, review-time limit repairs and replacement of old operator approvals. Standalone single-shot strategy tests remain available in Paper and controlled simulation.
- Static continuous strategies cannot receive manual orders on their existing grant. USD-M shares the manual account identity and keeps fixed margin books outside cash funding. AI clients can only propose Live orders.

- [Desktop funds and risk](docs/desktop-funding.md) refreshes after submission. Periodic refresh defaults to off. Paper reads the receipt and account together. The desktop shows stop acknowledgements and refreshes the strategy state. Restarting the same version remains open. Simulation checks do not establish Live readiness.
- Controlled Spot accounts can return or split all eligible principal with statistics or untriggered loss limits enabled. Valuation refreshes after journal confirmation. Missing evidence or a latched breach still blocks funding. See G01 and the development log.
- Spot FIFO accounting now handles a complete earlier purchase received after a later one. Replays preserve the corrected lot order. Where an intervening sale prevents a safe reconstruction, reconcile the conflict before resuming.
- Personal orders expire at the deadline, including at the final send check. Registering a new market requires matching market evidence. USD-M margin tiers must cover the authorized range.
- Personal trades and strategies share an account ledger with separate accounting and permissions. Strategy budgets still require explicit review. Controlled allocation tests confer no Live authority.

# Myrmeon 2.3.0 for Windows x64

## Build 29

The workbench supports manual entry, Agent proposals and pasted contracts. Review and confirm personal orders in Myrmeon. Receiving a proposal sends no order to a venue.

- Added diagrams for order entry, real-time execution and incremental account updates.
- Removed the generated personal order-count limit. Explicit and unclassified limits stay in place.
- Eligible Polymarket personal accounts reconcile available cash against verified wallet evidence. External holds reduce capacity without creating strategy orders.
- Indexed order changes reduce repeated work on the execution thread. Recovery rebuilds derived indexes and verifies outstanding obligations.
- Optional Polymarket private notifications can wake existing order checks. They remain off by default.

Local verification covered simulated orders, partial fills, cancellation, restart and installation. No live funds were used. One Reader disconnect during restart testing remains under review.

## Build 28

- Added a visible Restore account action for personal accounts. Maintenance recovery checks the original ledger, private operator binding and current account evidence. Emergency stops stay active.
- Separated personal account defaults from order amounts and retained explicitly configured risk limits. Eligible manually priced resting limits no longer inherit a signal deadline. Market-dependent checks still apply.
- Added personal order timing diagnostics and overlapped connection setup with allowance checks. Validation used local fixtures. See [recovery and compatibility](docs/manual-live.md#personal-requests-and-recovery).


- Personal order tickets can wait for the first account check. Expired requests require a new confirmation. The desktop distinguishes account checks from order decisions and shows specific protection reasons when recorded.
- If a writer fails before it can establish how many bytes reached the venue, the service preserves the pending liability for reconciliation.
- New personal accounts submit reviewed requests directly to the native order service without a strategy Worker. Repeated confirmations use the original request ID. Existing owners keep their original Journal and approval scope. Validation used local exchange fixtures only.

- Personal order tickets support Binance Spot and USD-M market and limit orders, Polymarket immediate buys and sells with price protection, and resting limits. New personal accounts reuse one funded personal allocation across successive orders. Review local limits before submission and cancel an older resting order from its original Activity entry. Additional strategies use separate allocations. My contracts supports scoped STOP, cancellation and reconnection. Activity follows the selected contract across ticket generations. [Scope and recovery](docs/manual-live.md#reuse-a-personal-account).

- One desktop supports personal orders and strategy imports in the current Windows login. Sealed operator profiles remain optional.
- Agents can write order, strategy and change drafts with `propose_contract`. The desktop checks the selected contract and order revisions before applying confirmed changes. Existing grants are retained. Agents submit Live order requests as proposals even when an older execution grant exists.

- Trading records show localized order states, page filters, fill and transport
  timelines, and verified rejection categories. Open Decisions for local refusals
  before an order existed. In My contracts select a submitted contract
  and expand an order to review cancellation of its unfilled remainder. A fresh
  status and explicit confirmation are required. Refresh to verify the outcome.
  Journal views retain the first and latest 31 events per order and indicate
  omissions. Old records without specific evidence show an unspecified reason.

- External Python and Rust strategies can opt into individual order and
  fill notifications and retain bounded strategy state in checkpoints.
  Existing snapshot callbacks remain available. See [custom strategies](docs/custom-strategies.md).
- The source tree includes a local process benchmark in `tools/check_callback_performance.py`
  for callback round-trip latency and throughput. It measures synthetic
  messages with a resident process and excludes venue latency.
- Under the [RSI Charter](RSI-CHARTER.md), an explicit veto from the
  assigned Meta-Researcher pauses research on the current objective until
  the reviewer withdraws it or the user directs resumption. This coordination
  rule grants no control over orders or reconciliation.

The source candidate adds a Python Paper callback host and a three-route
Replay and Paper regression. It includes cost estimates, timed reduction
quantities, optional scoped cancellation during wind-down and offline
tools for linked exits and coordinated multi-leg reductions. See
[custom strategies](docs/custom-strategies.md), [operator actions](docs/wind-down-design.md),
[local order groups](docs/local-order-groups.md) and [schedules](docs/exit-schedule.md).
Service-managed exit groups persist through the economic Journal. Operators
can opt in to a sequential handoff of eligible resting exits during Close
and stop. A separate Paper process coordinates multiple simulated accounts
and recovers pending confirmations. No external account service receives
instructions from that simulator. Venue execution remains unverified.

Continuous strategies can vary the averaging period, entry test, position target or budget, and local stop and take-profit levels. Supported conditional orders can bind one approved parameter at submission. Existing resting orders keep their submitted terms. See [Adaptive decisions](docs/capabilities/Strategy-and-learning.md#adaptive-decisions).

The operator can prepare first-owner Polymarket, Binance Spot and single-asset one-way USD-M contracts. The default preparation does not start execution. Existing owners and recovery state are preserved.

See [First Polymarket connection](docs/lane-operations.md#first-polymarket-connection) for prerequisites, review and recovery. Local tests use simulated account responses. No funded trading was performed.

## 2026-12-21 · Fill ordering and Windows regression

Polymarket retains native fill IDs for deduplication. Recovery sorts verified fills collected together by block height and numeric log index. Polling orders only the receipts for one order in the current pass, still bounded to two transactions. Existing journal entries are unchanged. Live arrival across polls and orders, and correction after FIFO lots have already been consumed, remain unresolved. Identical principal commitments under every arrival order have not been demonstrated.

## Archive an unused Polymarket service · unreleased

Only the local wallet wizard can retire a reviewed legacy Polymarket opening. The same wallet gets a new credential revision with trading disabled. An independent new opening, Grant, allocation and strategy contract each need confirmation. [ADR-0013](docs/adr/0013-polymarket-handoff.md)

## Windows shutdown report polling

A temporary sharing violation on supervisor-report.json interrupted shutdown observation. The launcher now retries only the read within its existing deadline and verifies launch and command IDs. A test supervisor that already exited no longer masks the first error during cleanup. Six launcher identity checks passed. The USD-M restart, synthetic fill and shutdown rerun passed. All 54 accept.py stages ran in segments on Windows with PostgreSQL 16.15. The original package reported PostgreSQL 17.12. The final 12 stages used the corrected launcher and the same native build. The expiry case passed with durable expiry and explicit exit. Browser checks passed 16, manual replay passed 15 and Tauri IPC passed 5. This is an uninstalled candidate.


## Desktop account setup and connectivity

Authorize trading directly from the selected account in Settings. The first order or contract provides the market details. The desktop distinguishes exchange connectivity from local permission and follows the selected proxy. See [installation options](INSTALL.md).
