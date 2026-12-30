# ADR 0029 · Transferred inventory and recovered cost

Adopted for private 2.5.0 development. Extends [ADR 0016](0016-contract-funding.md). Installation and downgrade tests remain open.

## Decision

One committed transfer moves intact FIFO fragments, free units, open costs and attributed entry fees. The Core refreshes the position limits of each affected owner. No principal, new order authority or realized trade arises from the movement. Each strategy with a loss basis uses the same current bid at the movement cut. Its signed `position_flow` and `position_sequence` prevent a later acknowledgment from repricing history. Internal flow at account level is zero. Preserve previous peaks, daily basis and restrictions. A new policy starts at current verified equity. A missing required historical bid keeps the existing scope unavailable.

A flat desk can return verified ordinary surplus first, recovered transferred basis second and funded principal last. The [desk rules](../../native/myrmeon-core/src/capital/desk.rs) and receipt checks account for cumulative recovered basis in `revolving.transferred_basis_out`. Treating that money as revenue would inflate surplus. Charging it to principal would invent a contribution. A missing Task commitment permits a reviewed first contribution. A recorded zero after full return retains that Task's history.

[Realized performance](../../native/myrmeon-core/src/performance.rs) uses purchases plus incoming cost less outgoing and surviving cost. Positive redemption proceeds require recorded attribution. New events retain that fact with `retain_quote_proceeds=true`. Legacy events replay under the original rule. With insufficient evidence the denominator remains unknown.

## Compatibility and review

Zero transferred out is omitted. A nonzero field requires an updated reader. A missing sequence cannot be reconstructed from the latest market. See [transfer fixtures](../../../plans/2.5.0/evidence/phase3/transfers.md) for inverse and partial transfers, returns, full and compact restore, replay and the remaining process checks. Revisit before changing lot attribution, outflow priority or the recovery format.
