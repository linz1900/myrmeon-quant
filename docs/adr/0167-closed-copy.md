# ADR 0167 · Check a copied shutdown boundary before comparing a historical stream

Accepted for private development on 29 December 2026. Extends the [private migration rehearsal](../../../plans/2.5.0/evidence/engine/migration.md).

## Context

A Service can seal the producer and report counts while a supervisor is still waiting for exit. A later unconfirmed shutdown cannot authorize a rollback. The old final supervisor status retained the outcome but lost the exact sealed proof used for commit. The migration reader could take a boundary digest without checking which writer or commands produced it.

## Decision

The [supervisor](../../native/myrmeon-runtime/src/supervisor.rs) carries the already verified seal through the successful commit response. Publish it as `shutdown_boundary` only in an EXITED report after successful Service exit and confirmation that the managed tree stopped. Preserve the phase SEALED because those are the exact inputs to commit. A legacy drain without a Journal marker provides no such record. No new write to the Journal, authentication step or change to the existing STOP protocol is involved.

The [offline reader](../../native/myrmeon-core/src/migration/closed.rs) requires a separately retained digest over the entire original copy. Bind the STOP, shutdown command, account, risk domain, boot, writer, generation, reports, outstanding orders and Journal end to the last recorded shutdown event. Then run the original full replay, checkpoint and tail comparison. Return digests and counts only. The optional report field and new read-only command cannot start a writer, change a checkpoint or release an obligation.

## Limits

This path is limited to recorded LIVE_CONTROLLED boundaries. A process exit does not prove a clean Worker checkpoint. The external frontier and rule references need independent capture and validation. A newly calculated hash of a disputed copy cannot establish its origin. A missing original or an unexplained advancement requires forward review. See [input and scope](../closed-copy.md).
