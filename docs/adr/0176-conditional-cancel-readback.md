# ADR 0176 · USD-M conditional cancellation evidence


Accepted 29 December 2026 for the native USD-M adapter.

## Decision

Carry the Core's filled quantity, close activation quantity, confirmed working price and any terminal quantity into the read-only cancellation probe. Use scalar fields on the existing in-memory intent. Leave the persisted binding, exchange payload and approval checks unchanged. A fresh query cannot lower installed execution or replace a known activation size or working price. A known terminal cannot authorize an active child cancellation.

Use the monitor's signed parent transition check for both the initial lookup and a second lookup after a definitive parent refusal. Do not target an untriggered parent when there is contrary evidence of activation or execution. Require a correlated active child with positive remaining quantity. Keep the existing first-write check on each DELETE. The probe cannot post fills, release funds or prove non-delivery of an earlier cancellation.

## Limits

The copied facts describe intent preparation. The independent monitor and cold reconciliation retain responsibility for later reports and booked trade identities. A matching amount alone cannot prove complete custody. No new cancellation attempt or operator approval is created.
