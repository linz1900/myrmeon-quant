# Desktop funds and risk

[简体中文](desktop-funding_CN.md)

## Database and returns

If local PostgreSQL is unresponsive, check the original database before retrying. A settings mismatch requires checking which database holds the journal. Reinitialization is a separate [handoff](adr/0013-polymarket-handoff.md). A credential check alone cannot populate a missing service snapshot.

The total uses signed realized net profit from the selected account’s unique strategy books. Manual trades, transfers and unrealized gains are excluded. Missing, duplicate or stale data suppress the total. A strategy’s return uses its initial principal. A dash denotes an unknown result.

This guide describes the current desktop source. It makes no claim about a release, an installed build or end-to-end testing with a live account.

## Diagnosing a read-only Live account

Check service connectivity and synchronization first. If disconnected, verify the original Journal database and the actual exchange proxy listener. Saved proxy settings apply to new processes. Running programs can retain the old value. Avoid interrupting an active trading service to reload settings. Windows can start the existing PostgreSQL cluster separately at boot. Avoid duplicate registration with an existing database service. Starting the database grants no trading authority.

For personal Polymarket accounts, Funds & risk shows the original service’s pUSD balance, locked funds, external holds, open orders, pending settlement and covered outcome tokens. Check the snapshot time. A dash means unknown. Wallet availability is shown before external holds and local reservations. Older services can remain read-only. For verified accounts use Allocatable now. See POLY-01.

## Paper receipts and strategy stops

Paper returns the account view and receipt in one read. Pending operations use their original ID and the same verified request context. Each read obtains capital and runtime status once, without caching across requests. Preview and confirmation retain separate checks. Live APIs are unchanged. An unreadable prior review leaves account data visible with funding actions disabled.

After a strategy stop, the desktop reloads the installation or current version and shows the acknowledgement inline. Stopping a strategy leaves existing orders, positions and the lane intact. Verify the stop acknowledgement and worker exit separately.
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

In a Binance Spot or Polymarket contract, check the transfer from Manual before confirming. A new account budget covers this strategy and amount through contract expiry. An existing budget must already cover the strategy. A funded strategy shows a zero transfer even after a loss. If a reply is missing, check progress from the same review or reopen the same draft. A confirmed transfer stays in the book if activation fails. Check strategy status separately.

## Manage a shared budget or transfer funds separately

1. In Funds & risk, check Manual availability, external holds, the committed budget and currency. A dash indicates missing evidence.
2. Review the budget, expiry, strategy list, top-up and rotation permissions. Use the default group for a single group. Connecting an account grants no authority.
3. Choose the strategy and transfer an amount from Manual. Review the program, order limit, risk and expiry separately. A continuous cash strategy uses its funded book without entering principal again.
4. Use Budget and expiry to change the amount, date or both. Compare the old and proposed values. A new generation retires the previous generation’s trading rights. Confirm a fresh contract to continue. Live revocation is terminal.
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

A cancel request preserves reservations and confers no trading authority. Fills can arrive until the venue confirms cancellation. STOP, identity conflicts and pending ownership changes still apply. Replacement contracts, cancellation across restart and disposal of positions filled after expiry remain open.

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

The desktop previews grant renewal when needed, transfer and activation together. Available transferred holdings allow activation without new cash. Each step has a receipt. A failed activation does not reverse or repeat a confirmed transfer.

A live renewal can replace an expired rejection for the same account, binding, grant and generation. The reviewed request carries the prior proof. Native control verifies it again. A closed renewal receipt reports that activation and order submission never started. An unverified renewal does not imply rejection by the exchange.

The live desktop forwards reviewed position transfers through the existing principal command. A transfer refused locally before dispatch ends the request without starting a worker. A missing reply after dispatch requires an original-command lookup. A longer contract for an existing strategy can include a term extension in the reviewed transfer. Move inventory before starting a strategy that uses the source book.
