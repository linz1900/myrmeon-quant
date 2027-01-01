# Desktop funds and risk

## What reduces the available balance

Expand the balance to inspect local reserves, external order principal and the upper bound on external fees. These amounts are already reflected in the calculation. Do not subtract them again. A fee cap covers a possible charge until the actual fee is known. External amounts require the same verified observation as the displayed balance. Older services may omit this detail. Missing information is never interpreted as a zero charge.

A successful local balance check belongs to the current reader request and service generation. When its evidence expires, Settings clears the success indication even if background refresh has stopped. A missing currency, inconsistent breakdown or malformed amount leaves the balance unverified. Refresh the account to request a new observation. This check moves no money and changes no permission.

During STOP or recovery with known order reserves, Funds & risk can show the same verified available amount in read-only mode. The verification expires at its original deadline. An incompatible writer, credential generation, resource observation or ledger version leaves the amount unavailable. Viewing a balance cannot restore trading or start a transfer.

## Cash after termination or revocation

Expiry, a confirmed early contract end and withdrawal of the funding delegation release settled idle cash to the eligible account balance. Pending orders keep their reserves. Later releases automatically increase free cash by the remaining amount. A resumable pause preserves the contract. Dedicated allocations stay private while active. Account settings show available cash, reserves and exchange cash. Balance details explains the ledger total. Contract limits and placement authorization still apply.

## Cash after expiry

The shared order budget automatically includes free settlement cash of retired allocations in the same pool. A formal principal return is a separate accounting action. The strategy cannot resume on the strength of its old funds. See [manual orders](manual-live.md).

## Reading balances during recovery

Exchange available funds, locally reserved amounts and ledger capacity can differ. A missing order keeps its original maximum debit including applicable fees. Already reflected venue holds are not deducted again when their identity is proved. An unverified incoming fill provides no spending credit. The amount available to an instruction is also limited by its contract, inventory and account risk checks.

The first observation after a scoped restart uses the per-asset inventory guard. A pending token recheck can leave unrelated balances usable. A confirmed uncovered shared obligation is different. [Execution protection](execution-protection.md) describes each decision.

## Recovery of transferred positions · 29 December 2026

Private development now checks source and destination shares against each original purchase, transfer receipt and remaining lot when restoring the desk. If quantities, cost or fee basis disagree, preserve the image and original Journal for reconciliation. Do not recreate the transfer from current balances. No change to ordinary approvals.

The private offline command `myrmeon-control verify-spot-transfer ORIGINAL_PIN PURCHASE_PIN TRANSFER_PIN` accepts the retained synthetic desk capture on standard input, up to 1 MiB. Use binary input and pins from the separate pre-loss parent record. Only one controlled Spot purchase with one desk transfer, an unused second preview and subsequent revocation is covered. It prints local strategy amounts, a terminal digest and no send authority. Exit 2 leaves the observation unverified. Keep the output private. See [the exercised example](../../plans/2.5.0/evidence/engine/transfer-observer.md).

## Competing native child orders · 29 December 2026

After an interrupted session, a list leg or triggered order can conflict with another order even if no fill is visible. Keep the affected reserves in place. Compare the original parent, child and market with the account history before retrying. A fresh grant cannot decide which order owns an execution.

## Spot ownership and interrupted control · 29 December 2026

In a Spot contract's details, expand original purchases and transfers to compare the original book with all other books. A transfer does not sell the asset. Cumulative quantities can include repeated trips. Remaining cost and paid entry fee use the quote asset. The fee is already included in recorded charges. Do not add it again. Order reserves are separate. Unsettled amounts cover the entire strategy book. Account charges without a verified link stay outside this contract. Earlier history providers may omit these details.

## Queued orders and account restrictions in 2.5.0 development

A brief account restriction can stop an order that was already queued. Clearing it does not send the old order. If a gateway log shows RISK_RESTRICTED with PROVEN_NOT_SENT, check outstanding orders, reserved funds and the account state. That reason alone does not imply the strategy authorization expired. A different order still needs current funding and authority. A POSSIBLY_SENT attempt requires reconciliation before considering any replacement. See [the order checks](adr/0159-queued-capital-risk.md).

## Finding the owner of an order in 2.5.0 development

In **My orders**, select a strategy name to see the original contract version, instrument and available status. Expand **Contract and order IDs** for the recorded references. If a strategy has been replaced, check the version before using **All contracts** to manage it. Personal orders use the label `manual`. Their reservations stay on the personal book.

Open **Fills** to check individual charges and expand **IDs** for the venue trade ID. **Total fill fees** covers the recorded trades for this contract, grouped by currency. It excludes other charges such as funding. A book debt may remain even when the contract has no unresolved orders. In the post-RC01 development build, open **View original contract** and choose **Orders** for a verified Spot order. On the page containing that order, compare **Net fill movements including fees**, **Original lots remaining in this book** and **Order reserves**. Fees are already included in net movements. A later sale by another contract can reduce the remaining lots without changing the earlier cash movement.

For prediction claims, use the same view to compare posted fills with the remaining shares. A transferred or redeemed share can leave the book without a new sale. Fill movements exclude payouts, redemption fees and anticipated proceeds.

For perpetual contracts, compare **Realized P&L before fees** with **Realized P&L after fees**. **Margin added** and **Margin released** show collateral moved by the fills. Do not add either figure to P&L. Funding, shared position value and unrealized changes are outside these totals.

If history is behind the Service or the product differs, the desktop hides the settlement summary even if the selected order still matches. Select **Refresh history** to check the status and Journal again. This read does not submit an order. Older versions may have no settlement summary. Check account records for transfers, balances and debt. The shared book warning gives no debt amount attributable to an individual contract.

## Checking a fill after contract replacement

Open **My contracts**, find the original contract, expand **Details and original receipts** and choose **Inspect receipt**. Open **Order history**. Check the selected contract and Journal prefix before opening the order. Compare the symbol, order and **Venue trade ID** with your record. A late fill still belongs to its original order, even after a replacement begins. In the development version, select the strategy on a completed order in **My orders** to open **Historical contract · Read only**. The original admission and contract records must still be available. This view has no authority to cancel the order or stop the successor.

The timeline can show a Binance trade ID when the saved fill supplies a verified decimal identifier. Older records and unsupported formats may omit it. A missing label does not mean there was no fill. If the Journal or contract scope changes while paging, refresh and start again at the first page.

## Grant controls in the private 2.5.0 build

The controlled Spot test desk offers **Limit total grant principal** and **Set a grant deadline** on a new authorization. Both start on. Turning either off requires an explicit review. A Task always needs a finite limit. With the total off, available funding still depends on the account ceiling, other commitments, cash and Task limits. An unavailable value does not mean a limit is off. With no Grant deadline, individual contracts still expire and revocation and STOP still apply. Ordinary LIVE and PAPER accounts do not offer these controls.

For an eligible active Grant, choose a custom deadline or add 24 or 48 hours to the confirmed deadline. Check the proposed time and the unchanged terms before confirming. If the preview shows a replacement, return to the overview and inspect the changed terms. The current deadline remains in effect until confirmation. An expired review must be prepared again.

[简体中文](desktop-funding_CN.md)

In 2.5.0 development, search My Contracts by account alias and strategy. Check the contract reference before selecting an action. A receipt with no verifiable match to the current book appears separately. Search for the old contract reference and use Inspect receipt to check its original status. In Trading Records, use the account and market labels to find an entry. Instance numbers only distinguish duplicate names in the displayed list. Use the lane and PAPER installation IDs in details to compare records across sessions.

## Reading orders in 2.5.0 development

In **My Contracts**, open the original receipt and expand **Order history**. The current snapshot covers active and selected orders. Its strategy warning can cover other orders. History shows the current page separately from the totals for the scope in the Journal details. An unknown outcome can also count as an unresolved obligation. A missing summary does not establish that the contract has no orders.

For a replaced strategy, start from the receipt that placed the order. The development history reader follows the original order through later fills even when the successor reuses its strategy ID and version. If the original binding cannot be verified, treat that history as unavailable. An empty strategy page can coexist with a blocked account. The controlled recovery reader keeps outside orders separate, including orders that share a client ID with a strategy order. An order disappearing from the open list does not establish cancellation or available funds.

If the Journal changes between pages, use **Refresh history** to restart from the first page. Even a repeated trade ID can be part of a later snapshot with different totals. A handoff describes transport only. It cannot confirm acceptance or a fill. If cancellation history is incomplete, keep the original order under observation and avoid a duplicate request. A terminal order can still have cash, quantity or fees held for settlement.

The read-only `contract-status` command uses the original receipt. It can report historical rows while current restoration is unknown. Check the scope before comparing totals. A personal request snapshot has no all-page Journal total.

## Position takeover in 2.5 development

The position takeover preview lists which contracts a replacement will retire before the transfer. A transfer failure cannot restore them. Refresh the review if the list changes. The bridge checks the list before sending. [Core checks the same review](adr/0037-position-takeover-review.md) at commit. A stale preflight requires a new review. A rejection after native registration can keep the generation reserved until its proposed expiry. An unknown outcome can remain blocked even later. Keep the original confirmation and verify its status before trying another authorization. Commands issued before this feature retain their original evidence.

A new position transfer following authorization needs verified before and after financial revisions. An old authorization without this evidence cannot start a new transfer under the old review. Check the authorization separately because it may have committed. Preserve the original receipt and attempt files. An already attempted transfer can be checked by its original identity without submitting another command.

The private development build offers [manual deadline extensions](adr/0038-private-grant-extension.md) on eligible active grants. Check the review before confirming. Identical terms send no command. A later deadline alone preserves existing contracts. Replacement retires them. The desktop has no automatic renewal switch. A [controlled operator experiment](adr/0067-controlled-grant-renewal.md) is separate from desktop approval and requires a running watcher.

## Database and returns

If local PostgreSQL is unresponsive, check the original database before retrying. A settings mismatch requires checking which database holds the journal. Reinitialization is a separate [handoff](adr/0013-polymarket-handoff.md). A credential check alone cannot populate a missing service snapshot.

The total uses signed realized net profit from the selected account’s unique strategy books. Manual trades, transfers and unrealized gains are excluded. Missing, duplicate or stale data suppress the total. A strategy’s return uses its initial principal. A dash denotes an unknown result.

This guide describes the current desktop source. It makes no claim about a release, an installed build or end-to-end testing with a live account.

## Diagnosing a read-only Live account

Check service connectivity and synchronization first. If disconnected, verify the original Journal database and the actual exchange proxy listener. Saved proxy settings apply to new processes. Running programs can retain the old value. Avoid interrupting an active trading service to reload settings. Windows can start the existing PostgreSQL cluster separately at boot. Avoid duplicate registration with an existing database service. Starting the database grants no trading authority.

For personal Polymarket accounts, Funds & risk shows the original service’s pUSD balance, locked funds, external holds, open orders, pending settlement and covered outcome tokens. Check the snapshot time. A dash means unknown. Wallet availability is shown before external holds and local reservations. Older services can remain read-only. For verified accounts check Available balance before a new order. A transfer limit only applies to a dedicated allocation. See POLY-01.

## Paper receipts and strategy stops

Paper returns the account view and receipt in one read. Pending operations use their original ID and the same verified request context. Each read obtains capital and runtime status once, without caching across requests. Preview and confirmation retain separate checks. Live APIs are unchanged. An unreadable prior review leaves account data visible with funding actions disabled.

In the private 2.5.0 contract inspector, a confirmed strategy stop displays its receipt before the desktop asks for current status. Check the strategy, target and time received. A tag-only receipt identifies the strategy tag. A bound capital receipt also identifies the reviewed generation. A newer status can disagree with a historical stop. If the status check fails, keep the receipt in view and refresh the original contract before acting. Closing or switching the inspector clears its local copy. Working orders can still fill and positions remain. Verify Worker exit and settlement separately.
“How to restart” displays guidance only. The running service cannot directly restart the same strategy version after its worker exits. Starting the lane or resubmitting the identical plan does not resume it. Completed one-time contracts are not replayed. See PAPER-01.

## Open orders, positions and settlement

Automatic refresh is off by default. Choose 5, 10, 30 or 60 seconds in Settings or refresh manually. Open orders, positions and settlement use the lane list. After three seconds the display identifies a historical snapshot without starting another read. Zero open orders can coexist with a position. Missing history cannot prove an empty account.

Funding submissions reuse the receipt and refresh affected data even on rejection, partial completion or an unknown outcome. Unresolved receipts can trigger up to four automatic follow-up checks by original ID. These checks never resubmit the command. A manual order submission reads the first page of Activity so opening it immediately can reuse the query. Previews and discarded drafts do not trigger a submission refresh.

## 2026-12-20 · Prepared Paper refresh and stop

A fixed-capital prepared Paper contract shows its configured limit, not a spendable balance. Refresh checks the visible records, funding and receipts. Unavailable durable history remains unverified even if this is the first run. A missing or null stop reason uses the operator default. An explicit blank reason is rejected. Strategy stop requires Paper permission. Confirm the strategy acknowledgement separately from worker exit.

## 2026-12-20 · Funding dialog responsiveness

The funding host retains up to two idle bridge processes. Each request resolves its own scope and authority. Failed calls are never replayed. The dialog distinguishes preview, confirmation and lookup. Waiting ends after 30 seconds without cancelling a possible write. Check the original ID. A matching terminal receipt updates a pending dialog. Closing an idle dialog no longer repeats both reads.


## Find the right account

- **From a strategy** open **Strategy center → Strategies**, select the strategy and choose **Allocate funds to strategy**. The page carries over the strategy ID. Verify the selected account separately.
- **From an account** open **Strategy center → Live trading**, select the account and choose **Funds & risk**. Check the environment badge, account ID and settlement asset before every confirmation.
- **For simulation** open **Strategy center → Paper Trading**, select the paper lane and choose **Paper funds & risk**. Check the lane ID even if it resembles a live account ID.

## Start a cash strategy

In the development version after 2.5.0, an ordinary Binance Spot or registered Polymarket continuous strategy can use the available account balance directly. Leave the initial transfer out of the draft. Review the strategy, instrument, maximum order, funding limits and expiry, then choose **Confirm and submit**. Check **My contracts** for activation and **My orders** for individual orders. Submission alone proves neither execution nor a fill.

- With no prior funding grant, the review can authorize this strategy alone. The grant and task limit use the lower of the configured cap, current free desk cash and any applicable venue draw limit. The limit must be positive and finite. The strategy does not receive this money in advance.
- If you already know the strategies, list them together in **Funds & risk**. To add one later, open its new account-funded contract and check the proposed addition, task, limits and deadline. **Confirm and submit** adds the named strategy during activation. A running strategy keeps its orders, reserves and original limits. Ordinary renewal alone keeps the existing list.
- This operation needs an existing single task, a new strategy without a book and an instrument already covered by the grant. It cannot be combined with a principal or inventory transfer. A changed grant requires a fresh review. If confirmation times out, check the original request. Never assume the Worker started just because the contract was accepted.
- An explicit initial allocation requests dedicated funds. Existing shared and dedicated books retain their terms. An inventory transfer still requires its own source and quantity checks. Fixed Paper and USD-M workflows keep their original capital requirements.
- If a reply is missing, check the original request. A confirmed grant or dedicated transfer can remain effective if activation fails.

**Available balance** comes from a current service observation. A dash means that the amount cannot be verified. Exchange cash, book balances and unused grant limits are separate figures. Do not add them. With 20 free and an order reserving 15 including fees, 5 remains available across manual and strategy orders. A zero-principal strategy reports deployed funds and P&L. It has no initial-principal return percentage or percentage-based principal alert.

## Manage a shared budget or transfer funds separately

When authorizing a group, the optional cumulative turnover limit applies across its strategies. It is separate from contributed principal, the order count and the per-order cap. Leaving it blank adds no turnover limit. Zero bars turnover. Use unsigned decimal amounts with at most eight fractional digits and a value below 999999999999999999.99999999. Review the group terms before confirming. A renewal preserves the turnover term.

1. In Funds & risk, check Manual availability, external holds, the committed budget and currency. A dash indicates missing evidence.
2. Review the budget, expiry, strategy list, top-up and rotation permissions. Use the default group for a single group. Connecting an account grants no authority.
3. For a dedicated book only, choose the strategy and transfer an amount from Manual. Review the program, order limit, risk and expiry separately.
4. Use Budget and expiry to change the amount, date or both. Compare the old and proposed values. For an extension, the original deadline applies until the owner confirms the change. If a reply is lost, check the original operation and the current grant status. A recorded request alone cannot establish the [confirmed deadline](adr/0039-grant-confirmation-replay.md). Check each contract’s own deadline after confirmation. Existing STOP decisions remain in force. A changed budget, an earlier future deadline or renewal after expiry requires replacement. A new generation retires the previous generation’s trading rights. Confirm a fresh contract to continue. Live revocation is terminal.
5. Check realized net PnL and optionally set an alert as a percentage of deployed principal. To return money to Manual or move it within a group, enter the amount, review the source, breakdown and recipients, then check the receipt. No exchange withdrawal occurs.

[Cash book rules and examples](cash-books.md) explain when to resolve orders and positions first. Live cash funding is for the verified owner of eligible Spot and prediction accounts. USD-M collateral, controlled fixtures and Paper have separate authority scopes.

## Check an uncertain outcome

Keep the operation ID. Use **Check original operation** in the dialog. After closing it, return to the same environment and account and open **Latest receipt → Recheck operation**. Compare the ID with the original. A receipt for another operation cannot resolve this one.

| Outcome | Next step |
| --- | --- |
| Review failed or expired before confirmation | Refresh the account, correct the scope or amount and request a fresh review. Switching accounts discards the open form. |
| Rejected or stale | Check the reason, grant, available balance and outstanding obligations. Recheck the original result before starting a new review. |
| Pending, unknown, partially completed or timed out after confirmation | Do not submit again or create another execution ID. Recheck the original operation and individual steps. If disconnected, reconnect to the original service and refresh. Keep unresolved funds out of further allocations. |
| Recorded | Verify the resulting book and balance. A recorded submission does not establish a running process or a fill. Check orders and fills in **Activity**. |

If the original result remains unavailable, retain the environment, account ID, operation ID and displayed time for the operator to reconcile. For an urgent stop, **Go to emergency stop** opens the management controls. Checking a receipt does not change STOP or resume trading.

## 2026-12-21 · Owner risk controls · Unreleased candidate

In Funds & risk, expand Account protection and choose the account or Manual. For a strategy, open its Strategy protection section. Select Adjust threshold or Disable metric. Check the scope, metric and values, enter a reason of up to 512 UTF-8 bytes, review and confirm. Daily loss uses the settlement asset and drawdown uses a percentage. Select Request resumption separately to recheck readings and responsibilities before clearing a trigger. Check unknown outcomes by original ID.

The desktop requires a connected, verified owner service and current account evidence. Pending operations, reconciliation conflicts, missing valuations or a missing daily basis can still block actions. There is no new basis attestation form. Global STOP remains independent. [ADR-0011](adr/0011-owner-loss-controls.md)

## 2026-12-21 · Dynamic cancellations and profit evidence · Unreleased

[ADR-0012](adr/0012-desk-cancellation.md) The owner can cancel an identified cash strategy order under its current contract, including after expiry, revocation or renewal of the same Grant. Cancellation reuses the service deadline, contract, allocation, grant generation, order revision and journal receipt. Automatic wind-down still requires a lease and approved exit terms. Group exit readiness checks the lease too.

A cancel request preserves reservations and confers no trading authority. Fills can arrive until the venue confirms cancellation. STOP, identity conflicts and pending ownership changes still apply. A restart can still leave cancellation unavailable when the previous writer did not close and its cancellation history is incomplete.

## Order recovery and refusal details

Open **My orders** and expand the order to check its identity and the last verified failure. For strategy actions also check the original contract. A refusal before submission may only have a request ID. A confirmed unsent order can show whether the Service stopped it before handoff or the Gateway stopped it before writing. Older records may show less detail. If the result is unknown, keep the original request and check the venue before taking further action.

A partially filled order can return to open status after its remaining quantity and booked trades agree with the venue and the journal is durable. Only the remaining quantity is cancellable. Funds stay reserved until the outcome is established. This check covers individual supported orders. Group orders, algorithmic futures orders and hedge mode have different requirements.

After a restart, check each contract control separately. Worker resumption alone grants no operator permission. Stopping new exposure and closing an existing position require different checks. A pending cancellation or incomplete prior cancellation history can still prevent a repeat request.

Revolving books defer the buy fee for open units. When POL costs lack a conversion, settlement is pending or attribution is uncertain, net profit and return are unavailable and alerts pause. Reporting leaves principal, fee liabilities, settlement and transfer eligibility unchanged.

## Archive an unused Polymarket service · unreleased

In local account setup choose Polymarket, then the option to archive a never-traded service. Check the account and revision and type the exact confirmation shown. Cancel if any responsibility is uncertain. The local ID and verified wallet remain. Check that live sending is off before preparing a fresh service directory and empty journal. Use the newly observed balance only once. Do not run the old service or restore its catalogue over the new one. [ADR-0013](adr/0013-polymarket-handoff.md)

## 2026-12-22 · Position transfer (implementation milestone)

`TRANSFER_POSITION` moves only explicitly selected free inventory between books of the same desk
account. Sources may be the Manual book or a revolving allocation; the destination is a strategy
allocation whose principal may be zero. The original fill reference, acquisition time, FIFO cost
and unamortized buy fee travel with each slice, and the full command is one journaled event.
Restore verifies per-fill surviving quantity and fee totals across every book. `capital_contract`
accepts an optional `position_transfer.sources` declaration and MCP `generate_contract` /
`normalize_contract` preserve it.

The desktop previews grant renewal when needed, transfer and activation together. When only the active grant’s term is short, review the extension and the separate transfer. A failed transfer leaves an accepted extension in place. If confirmation times out, check the original operation. Continuing after a verified transfer may start the strategy. A missing receipt cannot authorize a second submission. Available transferred holdings allow activation without new cash. Each step has a receipt. A failed activation does not reverse or repeat a confirmed transfer.

A live renewal can replace an expired rejection for the same account, binding, grant and generation. The reviewed request carries the prior proof. Native control verifies it again. A closed renewal receipt reports that activation and order submission never started. An unverified renewal does not imply rejection by the exchange.

The live desktop forwards reviewed position transfers through the existing principal command. A transfer refused locally before dispatch ends the request without starting a worker. A missing reply after dispatch requires an original-command lookup. A longer contract for an existing strategy can include a term extension in the reviewed transfer. Move inventory before starting a strategy that uses the source book.
