# ADR-0161 · Preserve interrupted strategy cancellations across native order types

[ADR 0162](0162-capital-cancel-history.md) applies the same interruption evidence to resting reservations during contract replacement and a revoked desk return.

Accepted 29 December 2026 for development. Extends [ADR 0034](0034-spot-cancel-tail.md). [ADR 0028](0028-cancellation-evidence.md) still governs a recorded refusal and an independent follow-up observation.

## Problem

A strategy can queue a cancellation before the Journal acknowledges the decision. A replacement can therefore see a valid resting order without the decision or DELETE outcome. An OPEN status, an empty local attempt field or a fresh approval cannot prove whether the previous request reached the venue. The original uncertainty rule covered only Binance Spot LIMIT GTC.

## Decision

Core retains the original logical order ID across an unclosed or skipped writer epoch. Cover open Binance Spot maker, trigger and list orders, USD-M resting and algorithmic orders and Polymarket GTC/GTD in addition to the existing Spot family. The parent ID covers an order list or algorithm. A child identifier alone cannot choose a different cancellation target. Proven personal origin keeps its existing durable dispatch barrier. Unaffected targets remain independently eligible. An immediate clean shutdown does not create a new gap or clear an earlier gap.

The existing Worker and operator paths consult this restriction. Display `CANCEL_HISTORY_UNVERIFIED` and refuse another cancellation for the affected order. Preserve the account reservation. A subsequent accepted status cannot clear the restriction. Terminal processing still owns economic reconciliation. No new manual approval is requested. A new grant cannot override missing history.

## Compatibility

A multi-epoch snapshot with an active newly covered order uses `myrmeon-core-native-cancel-tails/1` around the existing Core schema. `cancel_history_base_schema` retains the original reader requirements including client ranges, disputes and refusal receipts. `uncertain_native_cancel_tails_v1` is the ordered set of affected logical IDs across all covered types, including plain Spot if the account is mixed. An explicit empty set is meaningful for a clean chain. The last newly covered order closing restores the previous representation for any remaining plain Spot orders.

Reject missing, duplicate, ineligible or conflicting history and a downgraded multi-epoch image lacking the required coverage. Preserve original events for verified replay. An old reader cannot interpret the new schema. Outer recovery image formats have not changed. Product migration and mixed-writer deployment remain unqualified.

## Limits

This avoids issuing a second DELETE after uncertain delivery. It cannot choose a new actionable remainder or prove child execution history from an OPEN parent. A verified independent history resolving the earlier attempt and all relevant fills is still required before considering a new cancellation after a gap. See [validation](../../../plans/2.5.0/evidence/engine/native-cancel-tails.md).
