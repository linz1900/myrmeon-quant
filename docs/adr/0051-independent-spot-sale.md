# ADR 0051 · Confine an independent Spot sale to one handoff

Accepted on 27 December 2026 for controlled qualification. [ADR 0047](0047-mixed-spot-quarantine.md) and [ADR 0049](0049-missing-spot-fees.md) continue to apply to ordinary accounts.

## Problem

Two unknown local bids may match two anonymous venue bids. Assigning either by price and quantity can release the wrong funds. Ignoring the anonymous rows can understate both exposure and open order count. A domain-wide exception for a third strategy would also let unrelated placements through.

## Decision

The controlled [Core path](../../native/myrmeon-core/src/independent_spot.rs) requires one synthetic account, two Spot instruments, quote fees and complete bounded observations of the wallet, open orders and trade histories. Verify each book, current contract and original order. Reconcile the seller's native purchase, commission and remaining lot. Restrict the sale to that lot at the original price. Keep both bid holds and cover both native rows separately without debiting the ledger again. Reserve room for four potential bids and one sale. Apply ordinary risk and capital admission to the new order. A failed admission proof creates no new reservation. A conflicting update after admission must block the handoff even when a reservation already exists.

Include the exact cut in the accepted event. Regenerate admission during replay and verify the installation. A recovered reservation conveys no permission to transmit. The running [Service](../../native/myrmeon-runtime/src/service/independent_spot.rs) requires an authenticated route, a healthy Journal at the current head, a current Worker lease and the same evidence. A conflicting cut consumes the binding even before durability. A matching early request can wait. The first durable attempt consumes it regardless of outcome.

Only the resulting immutable queue item can carry the exception. The [Gateway](../../native/myrmeon-runtime/src/gateway.rs) checks a revocable generation under the first-write lock, both clocks and the existing lease, risk, STOP and generation gates. The account stays blocked. Clearing the block cannot revive a queued exception.

## Scope and reconsideration

Both fixture features are needed at the Service boundary. There is no operator or live client request for this path. The synthetic UID binding and recording peer establish no exchange authentication. Complete history fits one page per instrument. A bounded clone and scan are acceptable only for this qualification. Keep ranged writers, earlier quarantine, unknown out-of-scope exposure and live accounts fenced. Require authenticated venue coverage, independent freshness at the writer, other account combinations and workload evidence before extending it.

See the [resource cases](../../../plans/2.5.0/evidence/phase3/resource-fence.md#independent-sale-under-ambiguity) and [regressions](../../native/myrmeon-runtime/src/service/rc4_books/isolation.rs).
