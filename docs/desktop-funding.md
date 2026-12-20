# Desktop funds and risk

[简体中文](desktop-funding_CN.md)

This guide describes the current desktop source. It makes no claim about a release, an installed build or end-to-end testing with a live account.

## Paper receipts and strategy stops

Paper returns the account view and receipt in one read. Pending operations use their original ID and the same verified request context. Each read obtains capital and runtime status once, without caching across requests. Preview and confirmation retain separate checks. Live APIs are unchanged. An unreadable prior review leaves account data visible with funding actions disabled.

After a strategy stop, the desktop reloads the installation or current version and shows the acknowledgement inline. Stopping a strategy leaves existing orders, positions and the lane intact. Verify the stop acknowledgement and worker exit separately.
“How to restart” displays guidance only. The running service cannot directly restart the same strategy version after its worker exits. Starting the lane or resubmitting the identical plan does not resume it. Completed one-time contracts are not replayed. See [PAPER-01](../defect.md#paper-01).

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

| Badge | Available scope |
| --- | --- |
| **Live** | The private operator of an eligible personal Binance spot account can authorize and move principal between the original manual book and strategy books within that account. These changes affect real available balances. Allocation does not place an order, start a strategy or withdraw assets from the exchange. |
| **Controlled live** | A bound loopback rehearsal account may also offer plan checks, protection settings, profit policy and settlement. A plan check before allocation leaves formal contract preflight outstanding. These permissions do not carry over to Live. |
| **Paper** | Depending on lane permissions, check a contract, activate a continuous contract, run once or request economic recovery with an existing matching approval and a reason. Check the process, STOP, send permission and fills separately. A decision can produce no order. |

**Live eligibility.** The original personal service must be registered to the current verified credential revision, use the native Binance spot connection and charge fees in the quote asset. The page checks the original manual settlement book, service and gateway status, account synchronization and current risk evidence. Existing strategy processes or contracts prevent this principal-only workflow. Delegated agent access, perpetual markets and prediction markets do not qualify. Live grants fix maximum reinvestment at **0%**. This page offers no live contract activation, profit settlement or protection changes.

If only **Account checks** appear, follow the displayed next step. Check the account and its original binding in **Settings**, verify service connectivity and the last sync, then choose **Refresh**. A synced balance or an order status alone cannot establish funding permission. A dash means the value is unavailable. Do not count it as zero or as spendable cash.

## Authorize first, then allocate

1. In **Account overview**, compare **Manual free**, **Managed principal** and **Allocatable now**. Expand **Limits and grant** to check existing terms. If an active grant covers the selected strategy, proceed to allocation. A strategy outside the grant cannot use it.
2. For a first grant, choose **Set up strategy funding**. With a valid preselection, check the strategy and default task `main`, then enter the revolving principal limit. Otherwise supply the task and strategy ID as well. Under **Advanced options**, the task limit defaults to the principal limit, validity defaults to 30 days from preview, and top-ups and rotation start off. Only explicitly listed strategies are included. Review any extra IDs before proceeding.
3. Choose **Review impact**. Verify the account, asset, market, task, strategy list, limits, expiry and permissions. Use **Edit** to correct the terms or **Cancel** before confirmation. Confirming this grant moves no principal. Verify the recorded receipt and refresh the grant.
4. Choose **Allocate principal**, select the approved task and an eligible strategy without a book, and enter the amount in the displayed asset. Use a positive decimal with up to eight fractional digits. Check the book’s top-up permission. Review the fee, deadline and changes to manual funds, managed principal and remaining limits. Confirm once. Verify the receipt and the new book before taking another action.

Grant headroom alone cannot fund an allocation. The current manual balance and task limits also apply. If the amount or scope changes, review the revised terms before confirming.

## Manage and return principal

- **Add principal** uses an existing book. Both task and book must permit top-ups. Enter the amount explicitly. Losses continue to consume capacity.
- **More → Split** moves eligible principal to two distinct new strategies under the same task. Check both amounts, both top-up permissions and the source balance. Losses and the historical profit high-water mark stay with the source.
- **Return principal** sends eligible idle principal back to the original manual book. Select the source, check **Returnable principal**, enter the amount and review the before-and-after balances. Other cash and retained profit are excluded. If the action is missing, check open orders, positions, fees, settlement, contract status and pending transfers in **Activity** and the book details. Refresh after reconciliation.
- To change strategies, first verify the recorded return and updated manual and task balances. Use **Allocate to another strategy** when offered. A previously funded task needs both further-funding and rotation permission for a new strategy. Verify the new target and amount in a separate review.
- Under **Limits and grant**, **Renew** extends the expiry while preserving the approved terms. **Revoke grant** stops further use of that grant. It does not return principal. For an expired or revoked grant, **Exit book** may appear after outstanding orders and contract obligations clear. Review the specific book and amount within the short deadline. This separate return does not renew the grant or restore spending permission.

## Check an uncertain outcome

Keep the operation ID. Use **Check original operation** in the dialog. After closing it, return to the same environment and account and open **Latest receipt → Recheck operation**. Compare the ID with the original. A receipt for another operation cannot resolve this one.

| Outcome | Next step |
| --- | --- |
| Review failed or expired before confirmation | Refresh the account, correct the scope or amount and request a fresh review. Switching accounts discards the open form. |
| Rejected or stale | Check the reason, grant, available balance and outstanding obligations. Recheck the original result before starting a new review. |
| Pending, unknown, partially completed or timed out after confirmation | Do not submit again or create another execution ID. Recheck the original operation and individual steps. If disconnected, reconnect to the original service and refresh. Keep unresolved funds out of further allocations. |
| Recorded | Verify the resulting book and balance. A recorded submission does not establish a running process or a fill. Check orders and fills in **Activity**. |

If the original result remains unavailable, retain the environment, account ID, operation ID and displayed time for the operator to reconcile. For an urgent stop, **Go to emergency stop** opens the management controls. Checking a receipt does not change STOP or resume trading.
