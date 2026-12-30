# ADR 0157 · Verify retained redemption receipts and reservation completion together

29 December 2026 · Accepted for private development · Related to [ADR 0134](0134-reverted-redemption-fees.md)

## Context

A managed redemption creates a share hold before a sender can act. The Service uses a separate completion index to retire the plan. A later observation can arrive after STOP. A recorded payout and its linked index must therefore agree even when the total wallet balance looks plausible. The previous Core trusted an attached adapter receipt without reconstructing the amounts.

## Decision

Use one [economic projection](../../native/myrmeon-core/src/prediction_receipt.rs) for the Service and the Core. The adapter still qualifies the transaction, finality and chain state. When the finalized receipt is retained, reconstruct the burn, collateral, exact payout and wallet-paid POL fee. Compare the transaction, wallet, instrument rows and economic amounts with the posted fact. Retain the cumulative split in receipt order. A sponsored transaction charges the wallet zero. The owners still come from the authorized plan or attribution supplied with the observation.

On snapshot restore require the completion marker of each retained reserved settlement to carry the same fact digest and no second payout. Reject overlap with a pending hold. Replay applies the original timeline, STOP and completed-plan rules before a new hold. A final observation about existing shares can still arrive after STOP. Preserve the stop and apply that fact only once.

## Compatibility and limits

Keep existing journal and snapshot formats. An external observation has no managed hold. Legacy digest-only rows and adapter facts without receipt evidence cannot supply this comparison. A retained receipt cannot independently prove an external winner, identify a missing record after complete loss, or authorize a new transaction. The [local comparisons](../../../plans/2.5.0/evidence/engine/redemption-recovery.md) use only synthetic outcomes and wallets.
