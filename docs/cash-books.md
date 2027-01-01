# Cash book rules

## New account-funded strategies in development after 2.5.0

A reviewed personal cash strategy can use a zero-principal book. An order reserves eligible account cash only when needed. For example, with 20 available and no other constraints, a 15 reservation leaves 5 for both Manual and strategy requests together. A second 15 request cannot use the first reservation. A cancellation releases only the unused part after confirmation. Fills, fees and realized results retain the original strategy identity.

A new strategy can join a current single-task grant when you explicitly confirm its [first activation](adr/0221-strategy-membership.md). The shared ceiling and expiry remain unchanged. Existing orders retain their owners.

The transfer rows below concern explicit transfers. The strategy still needs a valid grant and contract. See [first activation and existing grants](desktop-funding.md#start-a-cash-strategy) and [ADR 0220](adr/0220-account-funded-contracts.md).

## Outstanding orders and the shared balance

A new instruction may use unused verified capacity under its own grant. The engine keeps existing holds, fees and booked inventory attached to their owners. It does not transfer another strategy's outstanding liability. An Agent can propose allocation through approved contracts. A fresh observation cannot expand a contract or release an unresolved debit. See [the funding display](desktop-funding.md) and [execution protection](execution-protection.md).

For Manual funding on Binance Spot and Polymarket pUSD. [简体中文](cash-books_CN.md) · [Desktop](desktop-funding.md) · [Reset](live-account-upgrades.md)

The owner sets the rules. Execution follows the latest confirmed, durable terms. A connection, draft or profit alert grants no authority to transfer, delegate or trade.

| Action | Owner decision | Enforced terms |
| --- | --- | --- |
| First approval | Budget, expiry, strategies, top-ups and rotation. Desktop starts with one group | Keep the current Grant and Task. Bind the account, credentials, asset, market, strategy scope and delegate |
| Budget and expiry | Edit total, group ceilings and date in one review. A valid term can end earlier at a future time | Each limit covers outstanding commitments. Task ≤ Grant ≤ account ceiling. A single matching group follows the total by default. Independent groups retain their reviewed values. After confirmed expiry the new deadline must exceed the previous one |
| Deadline only | Review a later deadline on an active grant | The private [extension](adr/0038-private-grant-extension.md) preserves generation, budgets, contract deadlines and STOP. Unchanged terms send no command. Check the [confirmed deadline](adr/0039-grant-confirmation-replay.md) after an interruption. A later transfer requires its own review |
| New generation | Confirm the complete terms | Retire previous trading authority. Preserve strategy scope, rotation, delegation and turnover. Old orders retain ownership. Live revocation is terminal. A new ID cannot erase history |
| Allocate or add | Select a book and amount | Confirm each transfer. No automatic replenishment. After a first draw, funding another strategy from Manual requires both top-up and rotation permission |
| Return or transfer | Enter a total for Manual or one or two approved recipients in the same group | Move non-principal cash first in reviewed order. An existing recipient and its group must permit additions. A source top-up restriction does not forbid outgoing transfers. Internal moves never double-charge the budget |
| Strategy and risk | Review the program, order cap, expiry and applicable position, fee and protection terms | Approval never starts trading. Omit duplicate principal on continuous cash contracts. Owners can adjust limits in either direction or disable a metric. Transfers never clear loss protection. Proposals cannot approve themselves |

Phase one moves reconciled idle cash. Resolve affected contracts, workers, positions, orders, reservations, fees and settlement first. Exit under inactive authority requires a separate review and no outstanding account orders. Reconcile discrepancies, unattributed fees or triggered protection before moving cash. Stopping a strategy does not cancel venue orders.

## Three independent amounts

- **Assets** come from the ledger, including cash, reservations, inventory and liabilities. Holds and settlement evidence also limit transferable cash.
- **Signed net inflow** is transfers in less transfers out. It can be negative. Transfers earn no PnL. Flow adjustments use pre-flow unit NAV and preserve drawdown peaks and loss latches.
- **Committed principal** includes deployed principal and historical charged losses. Non-principal value absorbs losses first. Only a deeper realized principal deficit increases the charge. Gains never clear historical usage. Any excess debt is a separate liability. Moving non-principal cash cannot release principal.

| Deposit 300 and close all positions | Cash | Net PnL | Commitment after full return |
| --- | ---: | ---: | ---: |
| Gain 50 then lose 50 | 300 | 0 | 0 |
| Lose 50 then gain 50 | 300 | 0 | 50 |

The second return contains 50 of other cash and 250 of principal. With a 3,000 budget, losing 500 and returning 2,500 leaves room for 2,500. Reviewing both limits at 3,500 restores room for 3,000. A separate transfer is still required. Sending 50 of A's gains to B leaves A's trading PnL unchanged and credits B with 50 of signed inflow and zero trading PnL.

## Returns and recovery

Settled cash retained in the book is usable under approved trading and risk limits. There is no profit policy, scheduled distribution or reinvestment fraction. The page alert fixes a target using deployed principal at setup times the selected percentage. It compares subsequent net gains on refresh while mounted. It carries no trading permission or background guarantee. Initial-principal return, closed gross PnL over entry cost and the account UTC daily unit-NAV change use distinct bases. Missing evidence gives an unavailable result. The risk-day boundary is unchanged.

Spot preserves FIFO and charges entry fees as quantities close. Late fee evidence cannot debit an already charged trade. Verified earlier buys can be inserted among intact lots. Unprovable ordering across a settled sale requires reconciliation. Prediction payouts follow share ownership. Another book's POL cannot pay a strategy's debt. USD-M retains wallet liability, fixed collateral, positions and funding outside cash transfers. Native tickets remain single-use. Tickets and USD-M retain their budgets. A separate static opening uses `opening_budget` only to establish its initial funding. Static cash accounts do not accept new strategy books. Use Manual for multiple strategies.

Use original command IDs to check receipts. Checkpoints and full replay restore orders, assets, fees, budget usage and closed generations. An expiry closes authority immediately and becomes durable only after journal acknowledgement. Clock rollback cannot reopen confirmed closures. **Stop old writers and reconcile actual venue state before reset.** Keep old data intact. Initialize fresh profiles and an empty database. Never relabel an old record.

## 2026-12-21 · Owner risk controls · Unreleased candidate

For verified Binance Spot and Polymarket cash accounts, the owner may set, raise, lower or disable daily loss and drawdown limits individually on the account, Manual or a strategy book. Existing triggers survive edits. Resume requires separate confirmation. [ADR-0011](adr/0011-owner-loss-controls.md)

## 2026-12-21 · Dynamic cancellations and profit evidence · Unreleased

[ADR-0012](adr/0012-desk-cancellation.md) The owner can cancel an identified cash strategy order under its current contract, including after expiry, revocation or renewal of the same Grant. Cancellation reuses the service deadline, contract, allocation, grant generation, order revision and journal receipt. Automatic wind-down still requires a lease and approved exit terms. Group exit readiness checks the lease too.

A cancel request preserves reservations and confers no trading authority. Fills can arrive until the venue confirms cancellation. STOP, identity conflicts and pending ownership changes still apply. Replacement contracts, cancellation across restart and disposal of positions filled after expiry remain open.

Revolving books defer the buy fee for open units. When POL costs lack a conversion, settlement is pending or attribution is uncertain, net profit and return are unavailable and alerts pause. Reporting leaves principal, fee liabilities, settlement and transfer eligibility unchanged.

## 2026-12-21 · Fill ordering and Windows regression

Polymarket retains native fill IDs for deduplication. Recovery sorts verified fills collected together by block height and numeric log index. Polling orders only the receipts for one order in the current pass, still bounded to two transactions. Existing journal entries are unchanged. Live arrival across polls and orders, and correction after FIFO lots have already been consumed, remain unresolved. Identical principal commitments under every arrival order have not been demonstrated.
