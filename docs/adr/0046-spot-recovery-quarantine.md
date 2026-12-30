# ADR 0046 · Quarantine unmatched Spot orders after a Service crash

Accepted on 26 December 2026 for private 2.5.0 development. This extends [order identity](0025-order-identity.md) and [per-order reserves](0045-spot-order-reserves.md) in the controlled Binance Spot lane. Production authority is unchanged.

## Problem

An authorized strategy can reach the peer before the corresponding order is in the durable Journal. With a verified earlier decision but no local order, the controlled account witness compared balances while ignoring an extra resting order. Two cold starts reported complete recovery. A stopped Service still required a fresh grant. The absence of a second write in that trial cannot establish safe admission.

## Decision

Compare the account page against signed order and trade evidence before the ordinary watch filters instruments. Use symbol and native identity, including list membership when present. A contradictory terminal, disputed terms or an unusable page prevents recovery of the affected orders and quarantines their monitors. The [controlled collector](../../native/myrmeon-runtime/src/binance/watch/reverse.rs) checks the witness UID against the read lease when available. Matching keys alone cannot prove complete account history.

Enable the new writer only with `client-range-fixtures` in the controlled lane. Require a verified nonempty earlier Journal prefix, a later recovery epoch, no client range or registration in progress, no local recovery targets, a scoped read lease and a consistent wallet around the full open page. The [Core](../../native/myrmeon-core/src/spot_inventory.rs) records a separate `myrmeon-spot-unranged-inventory/1` account observation. It binds the preceding local event, epoch, sequence and previous inventory event. Its range reference is null. The observation must contain or carry an outstanding external order. Replaying an unchanged scan is idempotent. A later empty page carries unresolved obligations.

Use the per-order fee calculation, retain unassigned obligations at account scope and expose no usable amount for this schema. Never create a local order, charge a strategy, manufacture a range, book a fill, release funds or grant a write from this observation. Persist through ordinary Journal recovery corrections. The [Service](../../native/myrmeon-runtime/src/recovery.rs) keeps the broad restriction and reports an external count. The historical accessor retains old projections. A current estimate requires v4 and the same financial revision, order basis and ledger.

## Alternatives and consequences

Attaching an orphan by client alias would invent ownership. Treating disappearance as cancellation would ignore possible executions. Reusing the range schema without a range would weaken its replay contract. This separate record adds a bounded startup read and another durable format. Older readers cannot be assumed to understand it. It adds no venue read to ordinary placement. The v2 through v4 range rules remain in force.

## Verification and reopening

See the [Service writer experiment](../../../plans/2.5.0/evidence/phase2/cancel-tail.md#service-writer-interruption) and [reserve checks](../../../plans/2.5.0/evidence/phase3/resource-fence.md#current-estimates-and-unassigned-orders). Replay validates predecessor links against the actual prefix. A compact snapshot alone cannot independently authenticate an omitted Journal predecessor.

Keep production recovery, empty-prefix recovery, mixed ownership, automatic resolution, independently spendable assets and first-write admission open. Revisit after complete venue history, durable writer exclusivity, owner attribution and separate negative admission tests. A later observation can never grant authority on its own.
