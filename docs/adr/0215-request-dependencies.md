# ADR 0215 · Request dependencies and independent observations

30 December 2026 UTC. Extends [ADR 0214](0214-market-visibility.md) and narrows its requirement for complete historical execution evidence when assessing a bounded new request. The full reconciliation procedure retains that requirement.

## Problem

A lookup miss can outlive a process. An older prediction fill may also lack receipt ordering evidence. Constructing a complete wallet history before admission made the availability of unrelated resources depend on every old record. Removing the old record would lose the identity needed to reject retries and the reserve needed to absorb late fills.

## Decision

- [Core](../../native/myrmeon-core/src/order_scope.rs) identifies each retained obligation from replay and the current missing-client set. Require unique binding, intact reserves, ledger invariants and a bounded shared account. Apply placement dependencies to each manual and strategy action, including same-instrument actions. Check possible self-match against affected orders, available inventory, fee exposure, shared cash, margin and owner limits. An old order result supplies neither a new grant nor spendable sale proceeds.
- [Service](../../native/myrmeon-runtime/src/service/order_isolation.rs) joins the current watch to the ledger. Acknowledgement of the journal entry precedes release. Recheck the selected request and bind the first write to current authority, market inputs and the writer fence. An intervening invalidation prevents the stale write. A strategy needs its own contract, lease and any required restart proof. Manual authority does not transfer.
- [Recovery](../../native/myrmeon-runtime/src/service/recovery_review.rs) separates current resource observation from background prediction history for bounded retained orders. A lookup miss keeps the original reference, remaining cash or quantity and applicable fee reserve. Historical work cannot authorize trading, manufacture a terminal state or rewrite a fill. A proved shared accounting contradiction invalidates current evidence. A timeout cannot resolve a contradiction. Keep configured whole-account witness requirements, explicit STOP and original resume rules.
- [Claim accounting](../../native/myrmeon-core/src/claim_fifo.rs) preserves posted legacy effects. Do not invent an execution position. Defer consumption where FIFO depends on missing order information. Deduplicate new facts independently of when the original request becomes queryable.
- On scoped startup, a recorded order absent from both authenticated lookups remains unresolved. The attached monitor continues transaction discovery. Reading trade pages before the Service can respond cannot establish a terminal without the missing status. Current inventory and direct identity checks still run.
- Load per-asset inventory guards from the verified local prefix before the first scoped restart observation. The Service cannot require a globally matched balance to start the guard which identifies a local shortage.
- Project pending predecessors into the writer. The Gateway uses the same Core crossing and inventory dependency check immediately before a first write. A predecessor change alone cannot revoke an unrelated queued request. A bounded detail increase seen before trade pagination is a negative observation only. Preserve it through a failed follow-up without crediting a fill.
- Consume the remaining liability across finalized logs in one history scan. An exact bound late execution waits for posting. Cross-bound identities, verified overages and uncovered external debits retain the specific facts for revalidation. Missing trade pages alone cannot establish such a fact. A matching execution position supplied later for a legacy posting does not rewrite its FIFO position.
- [Discovery](../../tools/research/myrmeon_markets.py) projects installed capabilities, observed subscriptions, local coverage and caller grants separately. [Public subscriptions](../../tools/research/myrmeon_subscriptions.py) share a Reader only for the same bound public input. Reading the directory starts nothing. Observation, recording and execution have separate lifetimes.

## Alternatives and consequences

An exception list by venue or order type would require new permission logic for each adapter. Ignoring outstanding liabilities could spend unavailable funds. Instead, adapters supply current facts and coverage. Missing proof of a shared resource can still block requests that spend it. An unsupported product, missing lease, invalid identifier range or absent data cannot become eligible through an order lookup error. Revisit the scope if durable facts can bound currently unallocated fills or margin differences.

## Verification

Use the [acceptance plan](../../../plans/2.5.0/RECOVERY-AND-MARKET-DATA.md) and the [manual restart driver](../../../plans/2.5.0/harness/check_manual_prediction.py). Require peer counts, retained balances, duplicate checks, stop checks and replay. Record source tests, ordinary archive tests, local installation and venue observations separately.
