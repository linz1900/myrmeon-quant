# ADR 0208 · Restore a reviewed PAPER subscriber from verified observations

Accepted on 30 December 2026 UTC. Extends [ADR 0205](0205-interrupted-paper-workers.md).

## Decision

Use a verified shared Spot pause, its original installation, accepted decision and immutable book. Loss of the Service or a Worker does not establish consent. The owner selects a durable Journal boundary, merges overlap by identity and verifies settlement. A [bounded projection](../../native/myrmeon-runtime/src/worker/reviewed_events.rs) reconstructs the original state and selects only matching order events. A missing prefix or uncertain boundary blocks continuation.

The reviewed Python source and the isolated Rust process implement the same versioned fill-history contract. Bind exact program bytes and staged resources. Carry the [Rust provider](../../native/myrmeon-runtime/src/worker/fill_history.rs) in the distributed Worker so independent deployments can stage the identical binary without a separate debug build. The Worker invokes the callback without order output and checks its state against the reference projection. Commit the economic cursor with state. Preserve the input and decision cursors. Require the original reviews for the fresh decision and first write.

## Consequences

This guarantees a verified state effect within the supported window. Arbitrary code, process globals and external side effects have no invocation guarantee. Retain the prior checkpoint and block uncertain retries. A new provider or a larger recovery window needs an independently checkable transition and new compatibility evidence. See the [contract](../custom-strategies.md) and [RV5 checks](../../../plans/2.5.0/evidence/engine/11-reviewed-callbacks.md).
