# ADR 0139 · Match a pending release refusal to its original input

[ADR 0155](0155-detached-paper-refusal.md) extends the controlled test after all lane processes exit. Ordinary Service behavior remains unchanged.

28 December 2026 · Accepted for private development. Extends [ADR 0136](0136-pending-refusal-durability.md).

## Context

A managed PAPER release can reject a proposal locally while an earlier commitment is unresolved. This receipt has no Core decision row. The accepted decision cursor can stay unchanged across many different refusals. Merely finding a numbered frame cannot establish which proposal it consumes.

## Decision

Keep the proposal digest and assigned frame digest together under the [Service input history](../../native/myrmeon-runtime/src/service.rs) lock for the owning strategy and manifest. Retain the pair by ordered cursor until the verified checkpoint acknowledges it. For ordered recovery in that Service, match the retained bytes at the exact cursor, validate the receipt, reject overlapping decision keys and share the existing 2 MiB original receipt budget with Core. Publish the additional originals only if the entire check succeeds.

The [Worker](../../native/myrmeon-runtime/src/worker/receipts.rs) must have one private proposal for a numbered PAPER pending release refusal. Require a matching original on replay, no order references and a receipt head at least as recent as the accepted decision cursor. Reject a duplicate or a recomputation that could replace the pending digest. Leave failed inputs unconsumed. A refusal does not advance accepted decisions.

## Consequences

No new wire or checkpoint schema. The retained pairs last only within the Service lifetime. After loss of the Service, stop without independent evidence. A durable suffix does not grant permission to rebuild the pairs. A [test-only checkpoint copy](../../../plans/2.5.0/evidence/engine/receipt-consumption.md) can demonstrate persistence across interruptions. It cannot publish a checkpoint, create a pause or grant trading authority.
