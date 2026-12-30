# ADR-0144 · Check the trade list against finalized wallet events

Accepted for controlled native prediction recovery on 28 December 2026. Extends [ADR-0143](0143-prediction-fill-history.md).

[ADR 0153](0153-controlled-claim-receipts.md) adds the separate parent commitment for closed controlled comparisons.

## Problem

An authenticated trade query can finish normally after skipping an order. A valid local prefix before submission has no transaction hash to query. Repeating the same empty page cannot reveal the omitted transaction.

## Decision

For registered exchanges on the local controlled Polygon peer, pin the finalized height and hash. Request wallet `OrderFilled` events over the last 2,048 blocks, inclusive of that height, with a lower bound of zero. The maker topic must match the funding wallet. Use a separate strict loopback operation. Keep the general RPC method list and production transport unchanged.

Read each transaction in the union of the event and trade indexes once during this comparison. Bind the receipt to its canonical block and finalized head. Check event position, transaction, emitter, topics and data against that receipt. Require the same event set and finalized head on the second read. A missing or changed receipt, invalid scope, duplicate log position or unstable observation makes the comparison unverified. The observation never writes an order, fee, holding or ledger entry.

Group trade quantities by native order and transaction. Repeated trade IDs for the same order must agree on transaction, condition and quantity. Compare the sum of distinct trade quantities with the sum of the signed receipt fills. This comparison permits an aggregated listing for multiple logs. It cannot establish a one-to-one mapping of display rows to chain logs.

A verified event absent from a successful trade listing, or a receipt fill missing from its in-range log set, produces a disagreement even when the Journal already owns it. The report can still identify a verified external execution. An external execution or disagreement blocks both ordinary recovery and personal recheck. A successful comparison cannot establish historical completeness or confer trading authority.

## Limits

The window covers registered routes only. Requests have a 1 MiB response cap. Existing row, transaction and receipt limits apply. The event set is limited to 2,000 positions and trade bindings to 4,000 order and trade ID pairs. Any limit violation blocks the comparison. A scan keeps the chain and finalized anchor but drops the preceding receipt from the cache after each transaction. Older transactions, joint omissions, previously unknown routes and cancellations without executions require other evidence. See [the controlled experiment](../../../plans/2.5.0/evidence/engine/prediction-logs.md).
