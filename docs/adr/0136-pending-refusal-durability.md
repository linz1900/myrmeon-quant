# ADR 0136 · Persist a pending release refusal before delivery

28 December 2026 · Accepted for private development

## Context

During shared PAPER resume the first order may be proven unsent while its release still awaits the Journal. A competing placement receives `RESUME_UNSENT_COMMIT_PENDING`. The Worker may then persist a later input cursor without advancing its accepted decision. One [interrupted owner](../../../plans/2.5.0/evidence/engine/perpetual-mode-comparison.md#interrupted-paper-receipts) retained input 48 when the Service had persisted only 47.

## Decision

The [Service](../../native/myrmeon-runtime/src/service.rs) keeps the refusal in the same ordered queue as its market input. The session writer appends the assigned bytes, syncs the continuous batch and saves its cursor metadata before attempting delivery. A replacement appending inherited frames recovers this rule from the recorded typed receipt. Normal message encoding, accepted decisions and the ordinary batching threshold remain unchanged.

A failed flush fences the store. Its in-memory durable cursor and count stay at the previous successful write. No retry may append that partial batch again. A verified checkpoint file must also be covered by the same owner's durable input head before the cache advances. Verify cursor eligibility, sync and evict under one ordered lock acquisition. Refuse the confirmation on failure. A managed PAPER suffix failure closes the scoped placement gate. Preserve the evidence for reconciliation.

## Consequences

Each affected refusal can add a filesystem sync. This occurs on the writer thread. Checkpoint verification and maintenance may wait on the shared suffix lock. The [process and fault checks](../../../plans/2.5.0/evidence/engine/durable-pending-refusals.md) do not qualify slow-disk latency. The old incomplete sample stays blocked. A durable frame may precede a failed socket write. Require a separate Worker observation to establish consumption. Neither event grants permission to resume.
