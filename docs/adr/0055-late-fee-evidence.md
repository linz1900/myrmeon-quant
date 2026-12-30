# ADR 0055 · Validate a delayed fee before installing a trade

Accepted on 27 December 2026 for account reconciliation in 2.5.0 development. This extends the recovery evidence in [ADR 0054](0054-history-consistency-and-pause-origin.md).

## Problem

An identified fill can reach quarantine with a fee amount but no currency. A later account statement can settle that uncertainty. Enriching the trade changes suspense and can apply the fill before a settlement ID collision or an invalid currency is reported. Refusing the statement afterward cannot undo that posting. Conversely, the same original incomplete trade can arrive again after the posting is durable.

## Decision

[Account reconciliation](../../native/myrmeon-core/src/account_observations.rs) checks duplicate keys across the page, typed optional owners and coverage of the underlying execution before enrichment. A previously recorded settlement key may be confirmed or disputed. It cannot enrich another trade. Require the matching client, instrument, native order, reported fee amount and a supported fee asset. A supplied strategy must agree. An ordinary simulated Spot order with explicit quote consideration follows its configured fee policy. Other Spot paths retain their supported quote, base and configured third-asset rules.

Use the installed fill as the accounting record. A matching TRADE_FEE acknowledgment adds evidence only. During [trade reconciliation](../../native/myrmeon-core/src/core.rs) an explicit-market Spot redelivery without a fee currency may compare against the installed currency when execution time and quote consideration match. The remaining identity and economics must still match. Preserve the existing zero-fee and legacy quote branches. Never infer the asset of a new unresolved nonzero fee from a different fill.

For a paused strategy, an account confirmation without an order event advances verified Journal coverage. It cannot become another fill callback, another charge or permission to trade. The controlled Worker comparison evaluates one subsequent fresh book. A draft has no authority to submit.

## Compatibility and limits

There is no new durable format, automatic correction of old disputes or authority change. Existing replay remains distinct from validation of new observations. A blanket rejection of incomplete redelivery would stop exact retries. Treating any matching native ID as sufficient would hide changed economics. Retain the conservative fallback on missing evidence. Revisit the rules before supporting fee corrections, different currency routes or account events as strategy inputs.

[Core regressions](../../native/myrmeon-core/tests/account_observations/late_spot_fee.rs) · [Validation](../../VALIDATION-2.5.0.md#delayed-fee-evidence-and-first-decisions)
