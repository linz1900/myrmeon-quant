# ADR 0134 · Preserve gas paid on a reverted redemption

28 December 2026 · Accepted for private development

## Context

A finalized, canonical transaction can revert after consuming gas. A wallet that paid the fee has incurred a cost even if it received no collateral. The configured transaction hash alone cannot establish which strategy incurred the cost. A different payer may also have sponsored the transaction.

## Decision

The receipt adapters retain the block, wallet, transaction, fee payer, fee asset and exact fee in wei. The [Service](../../native/myrmeon-runtime/src/service/prediction_redemption.rs) accepts the reverted fee path only for a positive fee paid by the selected wallet. [Core](../../native/myrmeon-core/src/prediction_reverted_fee.rs) records a single account observation with source `prediction-reverted-fee/1` under `RECONCILIATION_INSTALLED`. The wallet and transaction identify the same outcome across success and failure. An identical observation has no further effect. Conflicting evidence, including a later claim of success for that identity, fails before any posting.

The observation leaves cash, positions, share reservations and realized gross profit unchanged. It blocks settlement and new redemption reservations in this domain. Performance reports `PARTIAL` and `REVERTED_REDEMPTION_FEE_UNATTRIBUTED`, with net profit unavailable. The Service waits for the Journal to confirm the observation. A sponsored revert has no wallet fee to attribute. A revert grants no right to retry a payment, send a new order or release an existing hold.

## Compatibility and limits

An empty fee set leaves existing checkpoint schemas unchanged. A nonempty set requires `myrmeon-unattributed-redemption-fees/1`, its recorded base schema and matching transaction identities on restore. Old readers cannot safely resume from that checkpoint. The previous reconciliation reader expects a personal wallet transfer and cannot consume this record. Keep a matching reader and the original Journal. A downgrade across this observation has no supported conversion.

This decision preserves the outstanding obligation. Independent attribution, correction and release require separate evidence. No automatic allocation, conversion to the settlement currency or clearance is provided. See the [controlled comparison](../../../plans/2.5.0/evidence/engine/service-funding-and-redemption.md).
