# ADR 0034 · Spot cancellation across a missing writer tail

26 December 2026 · Accepted for private development · Extends [0022](0022-session-evidence.md) and [0028](0028-cancellation-evidence.md)

## Decision

A writer can reach the venue before its cancellation record reaches the durable prefix. OPEN after recovery describes the resting order. It cannot show that a prior cancellation has finished. Adding a synchronous Journal wait to ordinary strategy admission would change the submission design. Reusing an empty local attempt field would permit duplicate delivery.

On an unclosed or skipped writer epoch, Core marks open native Binance Spot LIMIT GTC orders that could have used the strategy path. A proven personal origin uses the existing durable dispatch barrier. Retain the restriction through later writer handoffs until a terminal order removes the obligation. An immediate, verified shutdown boundary preserves existing permissions and restrictions.

New worker and operator requests return `CANCEL_HISTORY_UNVERIFIED` for a marked order. Keep historical STATUS and identical receipts accessible. Wind-down skips those orders when selecting an independent eligible target. Multi-epoch images with an eligible obligation must carry `uncertain_spot_cancel_tails_v1`, even when empty. A missing marker requires verified replay. Keep older readers fenced.

For standalone Spot LIMIT GTC without smart order routing, a recovery observation of OPEN or CANCELED with zero execution requires a signed empty trade page for the same numeric order. An unavailable page retains the order constraints for retry. Contradictory rows require fresh reconciliation. The check applies to recovery and the first resumed observation. Ordinary active monitoring is unchanged. Iceberg and pegged variants share the recovery predicate. The process cuts used ordinary fixed-price orders. Full venue semantics for those variants remain unqualified.

[ADR-0161](0161-native-cancel-tails.md) extends this rule to additional native orders and specifies the mixed-account recovery image. The original single-family representation remains readable.

## Cost and reconsideration

This can restrict a legitimate cancellation even if the old writer never sent one. Reconsider only with independent evidence bounding the previous delivery and confirming an actionable remainder. The [controlled evidence](../../../plans/2.5.0/evidence/phase2/cancel-tail.md) includes a real process cut on a synthetic peer, paired image tests and known limits. This decision grants no venue access, independent trading or reader downgrade.
