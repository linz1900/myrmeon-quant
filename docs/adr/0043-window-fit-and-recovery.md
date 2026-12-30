# ADR 0043 · Window refits and resumable training

Accepted for private 2.5.0 development on 26 December 2026. Release validation remains open.

## Decision

The [Candle v2 learner](../../native/myrmeon-core/src/strategy/candle_learning/mod.rs) uses the previous model for two different purposes. The prior version and effective digest constrain which candidate can replace it. Only an uninterrupted online fit also inherits learned parameters, preprocessing and optimizer history.

A window fit starts from the frozen rows, configuration, projection and input random state. [Fit initialization](../../native/myrmeon-core/src/strategy/candle_learning/graph.rs) creates new weights, scaling and optimizer state. Adoption publishes the resulting random state, including in deterministic window replay. Launch and retry leave the visible model unchanged. Managed adoption still requires a durable payload and confirmation of the previous adoption.

A continuity break immediately revokes an obsolete frozen job and any prepared candidate. Launch, revocation and restore use the same origin checks for epoch, model version, effective digest and random state. The reader also checks the batch, attempt limit and model. An empty effective base is insufficient proof of continuity. The live component holds the old thread until it can discard its result. A process restoring the post-gap image has no such thread. Cleanup counters can differ. A break retains the adopted model and its confirmation record while preventing stale output.

## Consequences

Waiting for a subsequent poll left a reachable checkpoint with a job that could never resume. Waiting inside gap handling would tie input progress to training latency. Neither is required. The schema stays at v3 for `online.candle@2`. A mismatched job remains invalid. This change supplies no automatic repair for historical inconsistent images. It does not revise earlier confirmed weights or the legacy v1 checkpoint pin. Replaying the affected windows can change model and decision digests. Compare like builds and preserve historical evidence separately.

[CPU tests and Worker checkpoints](../../../plans/2.5.0/evidence/phase7/callbacks-and-refits.md) define the current evidence. Validate additional backends and older payloads before extending compatibility claims.
