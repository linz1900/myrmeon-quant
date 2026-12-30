# ADR 0172 · Transferred lots at restore

Accepted 29 December 2026. Extends [ADR 0029](0029-transfer-accounting.md) and [ADR 0164](0164-spot-origin.md).

An account-wide upper bound and membership among prior holders cannot distinguish a legal split from reallocating part of it in a resealed image. Restore now starts with the actual buyer's delivered quantity, original consideration and quote fee. Apply debits and credits to each fill and owner in receipt sequence. Match the original buy time, explicit source quantities, task, asset and destination. Debit surviving lots against the owner's remaining quantity, cost and unamortized fees. Zero units cannot carry residual basis. A positive remainder can include sales or redemption and creates no inventory. [Restore code](../../native/myrmeon-core/src/core_desk_capital.rs).

The additional maps are private to restore. Existing serialized receipts and transfer commands retain their shape. No additional approvals. Reject inconsistent evidence and preserve the original Journal for reconstruction. Bounds alone cannot authenticate a fully replaced history or reconstruct which sale consumed every fragment.

A separate [offline reader](../../native/myrmeon-runtime/src/bin/myrmeon-control/transfer.rs) compares the three external pins of the controlled single-buy desk case, checks the observed trade, reviews and committed receipts, and replays both sides of revocation. It emits diagnostic amounts only. The history importer still has no basis for guessing a transfer from missing records. See [observations](../../../plans/2.5.0/evidence/engine/transfer-observer.md).
