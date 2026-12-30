# ADR 0212 · Resume individual strategies and reserve shared cash

Accepted for the 2.5.0 workspace. Extends [ADR 0211](0211-order-isolation.md). The general account recovery decision stays in place. This decision adds a distinct, narrower source of send authority for previously running strategies.

## Decision

Account observations, automatic continuation and shared spending are independent. A user can request fresh observations from the selected exchange account and its original local writer together. A read ticket carries no permission to launch, resume or change that writer. A response must match the registration revision, writer, restore epoch and completed ticket. Freshness and later failures still matter.

A continuous strategy can opt into `restart_policy_v1 = RESUME_IF_RUNNING` in its approved definition. The [restart path](../../native/myrmeon-runtime/src/service/capital/restart.rs) requires the previous writer and matching epoch, grant, contract, worker session, input boundary and checkpoint. Only supported deterministic components can continue. Replay creates no placements. The new writer can derive a lease scoped to that strategy after restoring its obligations. It cannot clear a deliberate stop, extend a deadline, adopt an unrelated contract or restore the account's manual send permission. Revalidate authority, reservations, journal durability and current resource evidence through first write.

An open or unavailable original order retains identity, quantity, cash and worst remaining fees. If its responsibility can be bounded independently, another strategy can submit a fresh decision. Evidence of a new execution, a conflicting identity or a shortage of shared collateral can require reconciliation. Retaining an unresolved order never implies a new cancellation right.

[Shared quote](../../native/myrmeon-core/src/shared_cash.rs) uses settled free cash from the same account and settlement currency. A qualifying desk book and approved continuous contracts carrying `shared_quote_v1 = ACCOUNT_FREE` participate. Existing grants, tasks, order limits and account risk caps apply. Each decision checks cumulative demand and posts any source draws and reservations in the Core writer turn. The accepted event records exact contributing books because live unconfirmed capital changes can exclude a donor that would appear eligible during replay. Balances reconcile to a zero-sum net change across books. Repayment uses settled releases and proceeds. A confirmed fee delta can draw additional cash once. Profit, loss, margin and fees remain with the executing book. A hold does not charge a fee.

## Consequences

Models can propose contract terms. No remote allocator participates in settlement or chooses an order winner. The original contract digest controls eligibility. Legacy allocations keep their existing scope, and no migration invents restart permission. Each adapter must substantiate its resource claims. A desktop result, a proof over ledger events and receipt at a synthetic peer establish different facts. See [lane operations](../lane-operations.md) and [validation](../../VALIDATION-2.5.0.md).
