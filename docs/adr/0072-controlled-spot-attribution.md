# ADR 0072 · Retire a duplicate Spot hold after a delayed placement receipt

Accepted for private controlled fixtures on 27 December 2026. Extends the ranged inventory calculation in [ADR 0045](0045-spot-order-reserves.md). The separate [unranged quarantine](0047-mixed-spot-quarantine.md) keeps its original restrictions.

## Problem

A strategy or personal order may already have reserved funds when an open-order scan first sees its native ID. Until an original response establishes the binding, another customer order might have identical terms and the same client tag. Counting both exposures is conservative. Rejecting every later collision also prevents correction after the original placement is recovered.

## Decision

Use a separate `myrmeon-spot-attribution/1` recovery observation in the controlled Binance Spot fixtures. Preserve the meaning of existing scans. A discovery, query response or client tag cannot authorize this correction.

1. The [adapter](../../native/myrmeon-runtime/src/binance/mod.rs) marks a directly correlated placement on the synthetic route only. Require a fresh connection, a strictly framed response with unique JSON keys, a standalone NEW limit GTC and a consistent zero execution. A lookup cannot create that marker.
2. [Core](../../native/myrmeon-core/src/spot_attribution.rs) requires the exact installed receipt, the original personal request or unique approved strategy action, a started and handed-off attempt, a binding in the native index and a positive local reserve. Require the same account, symbol, native identity, price, side, original quantity and unchanged original alias in two complete observations. Require cumulative executions to match booked fills. Preserve all unrelated obligations and reject an incomplete batch.
3. Retire only the overlapping external debit in a temporary projection. Recompute the entire inventory including missing-order fee peaks. Bind the predecessor, scan, placement receipts, mandatory carry rule and derived projection digest in one recovery event. Reconstruct it on replay. An identical retry emits nothing. A caller must persist and verify the event before publishing any new state.
4. The attribution projection reports no usable funds and no proof of complete execution history. It cannot move money, post a trade, clear cancellation uncertainty, authorize a callback or grant a writer permission to trade.

## Alternatives and limits

Matching by appearance would falsely claim the outside order. A second settlement would repeat postings. Retaining all holds forever remains the conservative fallback when the original placement is missing. The additional proof requires a prior local reservation and a verified ranged prefix. No ordinary startup path invokes the transition. Revisit for genuinely missing local orders, earlier external postings, lists, renamed clients and partial histories.

## Verification

See [Core replay](../../native/myrmeon-core/src/spot_attribution_tests.rs), [two simulated strategies](../../native/myrmeon-runtime/src/service/rc4_books/isolation/identical_bids.rs) and [controlled results](../../../plans/2.5.0/evidence/phase3/resource-fence.md#delayed-spot-placement-receipts). [Two PostgreSQL commits](../../../plans/2.5.0/evidence/phase3/resource-fence.md#postgresql-commit-without-a-client-acknowledgement) separately cover losing the reply and restarting the Journal for both local bids.
