# ADR 0180 · Invalidate queued shared PAPER placements on a Spot book gap

Accepted 29 December 2026. Extends [the first shared write](0179-shared-paper-first-sessions.md) for RV5 and M03.

## Decision

A direct Spot execution feed on PAPER can operate without a native exchange adapter. Track its reported book gaps in the [Service](../../native/myrmeon-runtime/src/service.rs) by instrument, independently of the lifetime of the Reader. Clear executable depth, source freshness and both forms of cached price reference. Use the [existing recovery rule](../../native/myrmeon-runtime/src/service/execution_gaps.rs) for a complete, newer two-sided snapshot from each affected feed. Leave reference-only sources outside this execution check.

The shared resume contract binds the Worker to the configured instrument. On a matching gap, advance the strategy risk epoch under the [Gateway lock](../../native/myrmeon-runtime/src/gateway.rs) while the first placement review remains outstanding. An earlier queued placement then fails its existing risk check even if the book recovers first. The risk epoch does not block cancellation or revoke the operator approval. A fresh decision remains subject to the existing receipt, checkpoint, book and session checks.

## Limits

Ordering starts when the Service processes the gap and acquires the writer lock. A prior positive write retains its original outcome. No new persistent state, Live permission, automatic replay or change to the frozen package.
