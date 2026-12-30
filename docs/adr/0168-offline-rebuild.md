# ADR 0168 · Rebuild a missing checkpoint only against a pre-loss copy digest

Accepted on 29 December 2026 for private controlled copies. Extends [ADR 0167](0167-closed-copy.md).

## Context

A missing checkpoint prevents comparing a surviving historical stream with the checkpoint route. Simply choosing an earlier state can hide actions after the split. A new digest derived only from the damaged copy would permit the same mistake.

## Decision

The [offline reader](../../native/myrmeon-core/src/migration/closed.rs) accepts a separate repair request for an explicitly absent checkpoint. Replay only the original prefix to reconstruct its exact historical schema at its original sequence. The entire reconstructed canonical copy must match the original independently retained byte digest, including the supervisor record, STOP, manifest reference and outside observations. Then use the unchanged full replay, checkpoint and suffix comparison.

Export a diagnostic envelope containing the prior verification, the checkpoint digest and a read-only comparison at the terminal event. Retain outstanding obligations and keep send authority false. The original verification command still returns only counts and digests. Neither command installs the recovered image. An earlier checkpoint is never an alternative writer.

## Consequences

This costs another prefix replay and needs the original canonical encoding, sequence, schema and complete Journal. Preserve a damaged or conflicting artifact separately. Do not replace disputed evidence with an empty field. Loss of the original pin, unsupported encoding, advancement after the captured frontier and independent reconstruction of outside evidence require separate work. Keep the original [copy restrictions](../closed-copy.md). Revisit only with a separately verified publication and custody protocol.

The [Core regression](../../native/myrmeon-core/src/migration/closed_tests.rs) compares the regenerated terminal image with the uninterrupted image for three supported schemas. [Executable evidence](../../../plans/2.5.0/evidence/engine/closed-copy.md) records the measured scope.
