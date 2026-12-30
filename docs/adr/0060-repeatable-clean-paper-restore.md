# ADR 0060 · Repeat a clean PAPER attachment after Service loss

Accepted for development on 27 December 2026. Complements [ADR 0057](0057-managed-paper-catch-up.md).

## Problem

A scoped STOP can leave a sealed checkpoint with a successful Worker exit. An operator can approve a read-only inspection in a later Service epoch. The registry persisted `RESTORED_CLEAN` after verification. Losing that Service removed its authenticated session and left the registry at a stage the next owner could never restore. The status projection still showed STOPPED.

## Decision

Allow the [PAPER lifecycle](../../native/myrmeon-runtime/src/service_lifecycle.rs) to consider a previously verified attachment only in a strictly later epoch. The operator must supply a fresh approval for this epoch and generation, the original manifest and program, the same STOP command and the same final proof. Retries of the old command return the previous receipt. They cannot spawn another Worker.

Preserve both STOP fences, the writer and reconciliation checks, and the one-child rule. Clear the prior verification when recording the new launch. Require the [Service](../../native/myrmeon-runtime/src/service.rs) to reopen the sealed checkpoint and suffix and check the economic receipt anchor. The new Worker has to reproduce the verified facts before readiness. A read-only attachment does not consume market input, release the STOP or renew execution rights.

## Delivery while stopped

Mark the session as read-only before publishing its strategy binding. Exclude it from market cuts, financial callback dispatch and interval settlement notifications. Keep inspection readiness separate from execution readiness. A generic recovery message cannot set a read-only session's execution generation. Continue processing venue reports and writing the Journal. This also covers the time before a failed installation leaves the session table.

## Consequences

Owner loss can be followed by a new inspection without changing the strategy installation or rewriting its original checkpoint. A completed single execution remains decided. Resuming a paused contract with new economic observations and a fresh execution lease is a separate decision. LIVE is outside this change.

See [process evidence](../../../plans/2.5.0/evidence/phase5/worker-checkpoint.md#repeated-clean-paper-attachment).
