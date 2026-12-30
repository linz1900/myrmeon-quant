[简体中文](live-account-upgrades_CN.md)

# Trading account reset

## Separate an upgrade from an account reset

An installer refusal while the selected Service is running protects the selected program directory. Preserve the profile, database, original STOP, order identity and reservation. Use the documented maintenance shutdown and verify its receipt. If an offline handoff is required, record the absence of a clean exit and verify the durable prefix and holds before opening the new desktop. Changing the desktop selection does not resume a trading account. A missing historical order does not justify deleting the account or initializing another database.

The desktop reports an unreachable local PostgreSQL endpoint separately from `REINITIALIZE_REQUIRED`. Starting the original database cannot convert an old service. For an unused Polymarket binding see [ADR-0013](adr/0013-polymarket-handoff.md). An empty current order list alone cannot establish the absence of outstanding obligations.

**Breaking change. Reconcile actual exchange state before reinitializing.** Start with a new, isolated account profile, an empty database and fresh approvals. There is no supported import of prior account configuration, balances, contracts, receipts, snapshots or events. When a legacy approval, an unsupported record or `REINITIALIZE_REQUIRED` blocks startup, retain the original data and stop.

## Which files to keep

Keep the previous binaries, configuration, receipts and a consistent database backup offline. Stop new submissions and verify that every old writer has exited. Do not bypass ownership checks with a different alias. Never run two writers or change the schema label on an existing record.

## Before starting over

Reconcile exchange balances, holds, live and partially filled orders, unresolved submissions and cancellations, recent fills, fees and external activity. Check Spot inventory and quote balances, Polymarket pUSD, outcome tokens, outstanding redemptions and chain fees, and USD-M wallet liability, positions, leverage, collateral and funding. Resolve discrepancies and outstanding obligations in the original channel before starting again. Stopping a process does not cancel venue orders. New accounts do not adopt old orders or infer their FIFO cost.

## New opening

Live orders use native requests. Retired single-shot strategy grants, prior personal-account identities and incompatible request or funding records require a fresh start. A new review cannot replace an expired or unused approval, adjust legacy limits or convert a static strategy account into a Manual account. Never resubmit an old request. Review and confirm new orders individually. Resume a Manual account by registered account ID. A contract receipt cannot restart it.

Use a separate, empty profile and database. Re-register and verify the account. Review the observed opening, ownership, settlement currency, market, fees and risk limits. Never add historical sub-balances to the new opening. Approving the account does not authorize placement. Review individual orders or separately authorize strategy principal, allocate it and confirm the exact contract.

The shared Spot, Polymarket and USD-M manual account principal is `private-operator`. USD-M retains fixed margin books. The Manual-funded cash book uses `myrmeon-capital-management/6` events, `myrmeon-capital-state/4` state and `myrmeon-desk-contract-expired/1` expiry facts. Keep the matching binaries together. Restore Live from its own complete journal. Economic checkpoint plus suffix recovery is available for core comparison tests and eligible exclusive ordinary Paper services. Verify balances, reservations, principal, FIFO, fees, orders, fills, closed generations and STOP against the full replay. A failed reconciliation blocks new risk. Never truncate a log or retry an unknown order with a new identity. Downgrading to a prior binary on a new ledger is unsupported. After new activity, preserve the latest state and repair forward.

Live openings use `myrmeon-account/2`, journal events use `myrmeon-domain-event/2` and economic checkpoints use `myrmeon-economic-checkpoint/3`. Preserve expiry facts and historical commitments. See [cash books](cash-books.md).

Old configuration objects containing `reinvest_realized_approved` are rejected even when false. Review new fixed-budget backtest inputs. Keep prior signed grants, replay samples and ledgers intact.

No fabricated history is needed for an account without fills. Check prior registration, unresolved requests and external holds. A fresh database cannot clear existing credential ownership. For an unused legacy Polymarket service see below.

## Archive an unused Polymarket service · unreleased

Only the local wallet wizard can retire a reviewed legacy Polymarket opening. The same wallet gets a new credential revision with trading disabled. An independent new opening, Grant, allocation and strategy contract each need confirmation.

The operator must stop the old service, retain a consistent offline backup and confirm no previous orders, fees, redemptions or unsettled obligations. The wizard checks the registered service digest, credential revision, local reconciliation and zero order counters. It then reads wallet authority, matching collateral and complete empty open-order and position lists. Any failed check leaves the registration intact. A snapshot cannot prove all historical obligations have settled.

In local account setup choose Polymarket, then the option to archive a never-traded service. Check the account and revision and type the exact confirmation shown. Cancel if any responsibility is uncertain. The local ID and verified wallet remain. Check that live sending is off before preparing a fresh service directory and empty journal. Use the newly observed balance only once. Do not run the old service or restore its catalogue over the new one.

Isolated credential tests passed 40 with one ignored. Coverage includes an occupied writer, unavailable observations, nonempty orders or positions, retention of the other account, old revision rejection and an independently approved new lease. The wizard has not been run against a real account. [ADR-0013](adr/0013-polymarket-handoff.md)

For an unreachable local endpoint see [PostgreSQL service recovery](postgres-service.md).
